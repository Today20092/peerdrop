"""The v2 vectors of the baseline against the wire rules of `peerdrop_py.v2`."""

import asyncio
import ctypes
import errno
import json
import os
import struct
import subprocess
import sys
import warnings
from types import SimpleNamespace

import pytest
from peerdrop_py import peer as shared
from peerdrop_py import rules
from peerdrop_py.peer import Peer
from peerdrop_py.rules import Lost, Malformed
from peerdrop_py.v2 import (
    answers, capability, frames, hello, identity, messages, offer, receive, route, token,
)  # fmt: skip
from peerdrop_py.v2 import link as links
from peerdrop_py.v2.data import Header, read_header
from peerdrop_py.v2.manifest import Gathered, Intake, Invalid, Paged, answer
from peerdrop_py.v2.negotiated import Negotiated, Unsupported
from peerdrop_py.v2.pause import Board, Stop, Stops, Told
from peerdrop_py.v2.send import push
from test_fixtures import FOLDER, cases, reader

CONTROL, DATA, LIMITS, PATHS, HELLO, PRINTS, ROUTES, LINKS, MANIFESTS = (
    json.loads((FOLDER / f"{n}-v2.json").read_text("utf-8"))
    for n in ("control", "data", "limits", "paths", "hello", "fingerprints", "routes", "links", "manifests")
)
OURS = hello.frame_limits(hello.OURS)


def needs(message) -> list[str]:
    """Of the capabilities that are here, at least on the wire."""
    kind = message["type"]
    paged = kind == "manifest_ack" or message.get("page_index") is not None
    pause = kind == "pause" or message.get("item_ids") is not None
    delivery = kind.startswith("delivery_")
    ranges = kind == "range_request" or any(i.get("ranges") for i in message.get("items") or ())
    needs = {
        "fetch": kind == "fetch",
        "paged_manifest": paged,
        "delivery": delivery,
        "bao_ranges": ranges,
        "pause": pause,
    }
    return [name for name, needed in needs.items() if needed]


def read(frame: bytes, limits=OURS) -> dict:
    payload = asyncio.run(frames.read_frame(reader(frame), lambda: max(limits)))
    return messages.decode(payload, limits)


def parse(message) -> dict:
    return messages.decode(json.dumps(message).encode(), OURS)


def test_an_unfamiliar_name_in_a_greeting_does_not_enable_a_message():
    # This peer has no app extension handler. It still accepts the peer's hello.
    cases = json.loads((FOLDER / "experiments-v2.json").read_text("utf-8"))
    ours = hello.ours(route_policy="direct_only")
    assert not any(c.startswith("x-") for c in ours["capabilities"])
    for name in cases["app"] + cases["reserved"] + ["future"]:
        remote = parse(dict(ours, capabilities=["multi_transfer", name]))
        session = Negotiated("ab" * 32, ours, remote)
        session.require("multi_transfer")
        assert not session.has(name)
        # Known message types have their own parsers. An empty x-pair is legal
        # there, though the session still requires the pairing operation.
        if name not in {
            "x-pair",
            "x-pake-share",
            "x-pake-confirm",
            "x-preview_request",
            "x-preview_data",
            "x-peerdrop-hold",
        }:
            with pytest.raises(Malformed, match="unknown type"):
                parse({"type": name})


def without_nulls(value):
    if isinstance(value, dict):
        kept = {k: v for k, v in value.items() if v is not None and "later" not in k}
        return {k: without_nulls(v) for k, v in kept.items()}
    return [without_nulls(v) for v in value] if isinstance(value, list) else value


@cases(CONTROL["valid"])
def test_valid(case):
    message, frame = case["message"], bytes.fromhex(case["frame_hex"])
    got = read(frame)
    assert messages.needs(got) == needs(message)
    assert read(frames.encode(got, OURS)) == got
    # Codes and kinds of a later version read as their fallback.
    later = "later" in json.dumps(message) or "unknown" in case["name"]
    assert later or json.loads(json.dumps(got)) == without_nulls(message)


def extended(value):
    """`value` as a later version may send it: with one more field in every object (§3.2)."""
    if isinstance(value, dict):
        return {k: extended(v) for k, v in value.items()} | {"x_later": {"a": [1]}}
    return [extended(v) for v in value] if isinstance(value, list) else value


@cases(CONTROL["valid"])
def test_unknown_fields_change_nothing(case):
    assert parse(extended(case["message"])) == parse(case["message"])


@cases(CONTROL["malformed"] + CONTROL["raw"])
def test_malformed(case):
    with pytest.raises((Malformed, EOFError)):
        read(bytes.fromhex(case["frame_hex"]))


@cases(CONTROL["semantic"])
def test_semantic(case):
    with pytest.raises(Malformed):
        message = parse(case["message"])
        check = {"accept": answers.check_accept, "complete": answers.check_complete}
        check[message["type"]](message, parse(case["offer"]))


@cases(CONTROL["not_negotiated"])
def test_not_negotiated(case):
    if case["result"] == "token_invalid":
        # Known, so that it can be answered: never as an offer without it.
        assert "auth" in parse(case["message"])
    elif case["capability"] in (
        "fetch", "paged_manifest", "delivery", "bao_ranges", "pause", "x-exec-mode", "x-symlink",
        "x-text-intent",
    ):  # fmt: skip
        # This peer knows it, and `session` refuses it from a peer that does not.
        assert case["capability"] in messages.needs(parse(case["message"]))
    else:
        with pytest.raises(Malformed):
            parse(case["message"])


@cases(CONTROL["too_long"])
def test_a_long_frame_fails_on_its_length(case):
    allowed = case["allowed"]
    with pytest.raises(Malformed, match="too long"):  # and not for what is missing after it
        read(bytes.fromhex(case["prefix_hex"]), frames.FrameLimits(allowed, 4096))
    with pytest.raises(Malformed, match="inside a frame"):
        read(struct.pack(">I", allowed), frames.FrameLimits(allowed, 4096))


@pytest.mark.parametrize("constant", [b"NaN", b"Infinity", b"-Infinity"])
def test_unknown_fields_still_require_json(constant):
    with pytest.raises(Malformed):
        messages.decode(b'{"type":"probe","later":' + constant + b"}", OURS)


def test_only_repeated_known_fields_are_malformed():
    many = b"".join(f'"x{i}":0,'.encode() for i in range(3000))
    assert messages.decode(b"{" + many + b'"x1":2,"type":"probe"}', OURS) == {"type": "probe"}
    with pytest.raises(Malformed):
        messages.decode(b"{" + many + b'"type":"probe","type":"probe"}', OURS)


def test_a_message_without_a_list_has_the_lower_limit():
    probe = json.dumps({"type": "probe", "later": "x" * 5000}).encode()
    with pytest.raises(Malformed, match="too long"):
        messages.decode(probe, frames.FrameLimits(65_536, 4096))


@cases(LIMITS["boundaries"])
def test_limits(case):
    message = {"type": "hello", "protocol": 2, "capabilities": [], "route_policy": "auto"}
    try:
        parse(message | {"limits": case["limits"]})
        good = True
    except Malformed:
        good = False
    assert good == case["valid"]


@cases(LIMITS["effective"])
def test_effective_limits(case):
    name, want = case["limit"], case["effective"]
    sides = [hello.OURS | ({name: case[side]} if case[side] is not None else {}) for side in ("one", "other")]
    for one, other in (sides, sides[::-1]):
        assert hello.effective(one, other).get(name) == want


PEER = PRINTS["cases"][0]["peer_id"]


def negotiated(one: dict, other: dict) -> Negotiated:
    least = {"challenge": "5f" * 32, "limits": hello.OURS | {"max_concurrent_transfers": 4}}
    return Negotiated(PEER, *(parse(hello.ours() | least | h) for h in (one, other)))


@cases(HELLO["capabilities"])
def test_capabilities_that_both_have(case):
    one, other = ({"capabilities": case[k]} for k in ("one", "other"))
    for both in (negotiated(one, other), negotiated(other, one)):
        for name in case["negotiated"]:
            assert both.has(name)
            both.require(name)
        for name in case["refused"]:
            assert not both.has(name)
            with pytest.raises(Unsupported):
                both.require(name)


def test_the_registry_is_the_one_of_the_spec():
    assert list(capability.REGISTRY) == HELLO["capabilities"][1]["one"]
    parse(hello.ours())


@cases(HELLO["labels"])
def test_labels_are_apart_from_who_the_peer_is(case):
    both = negotiated({}, case["sent"])
    assert both.labels == {k: v for k, v in case["show"].items() if v is not None}
    assert (both.peer_id, both.fingerprint) == (PEER, PRINTS["cases"][0]["fingerprint"])


def test_labels_hold_nothing_that_disguises_them():
    assert identity.labels({"app": " \u202egnp.exe\u200b " + "x" * 99}) == {"app": "gnp.exe " + "x" * 56}


@pytest.mark.parametrize("case", PRINTS["cases"], ids=lambda c: c["fingerprint"])
def test_fingerprints(case):
    assert identity.fingerprint(case["peer_id"]) == case["fingerprint"]


@pytest.mark.parametrize("case", ROUTES["pairs"], ids=lambda c: f"{c['one']}-{c['other']}")
def test_every_pair_of_route_policies(case):
    routes = negotiated(*({"route_policy": case[k]} for k in ("one", "other"))).routes
    got = routes._asdict()
    want = case["permissions"]
    assert got.pop("direct_paths") == {"any": {"lan", "other"}, "lan": {"lan"}}[want["direct_paths"]]
    assert got == {k: set(want[k]) for k in got}
    for on, allowed in (("control_on", routes.control_on), ("payload_on", routes.payload_on)):
        assert {path: allowed(path) for path in case[on]} == case[on]


def test_where_a_path_runs():
    for address in ("192.168.1.2:1", "127.0.0.1:1", "[fe80::1]:1", "[::ffff:10.0.0.1]:1"):
        assert route.kind(address, True) == "lan_direct"
    for address in ("192.0.2.7:1", "100.64.0.1:1", "[2001:db8::1]:1", "[fd7a:115c:a1e0::1]:1"):
        assert route.kind(address, True) == "other_direct"
    assert route.kind("https://relay.example/", False) == "public_relay"


@pytest.mark.parametrize("policy", route.POLICIES)
def test_a_session_waits_only_for_a_path_that_a_policy_can_refuse(policy):
    class Conn:
        def paths(self):
            return []

    routes = negotiated({"route_policy": policy}, {"route_policy": "auto"}).routes
    assert asyncio.run(route.reached(Conn(), 0.05, routes.payload_on)) == (policy == "auto")


def test_a_connection_without_an_allowed_path_is_closed_at_once():
    class Conn:
        closed = None

        def paths(self):
            return [SimpleNamespace(remote_addr="192.0.2.7:1", is_ip=True)]

        def close_reason(self):
            return self.closed

        def close(self, code, reason):
            self.closed = code

    async def lost(conn, allowed, within=0.3):
        async with asyncio.timeout(within):
            await route.lost(conn, allowed)

    conn = Conn()
    with pytest.raises(TimeoutError):
        asyncio.run(lost(conn, lambda path: path == "other_direct"))
    asyncio.run(lost(conn, lambda path: path == "lan_direct", within=30))
    assert conn.closed == 0
    with pytest.raises(TimeoutError):  # it ended for another reason
        asyncio.run(lost(conn, lambda path: False))


def test_a_connection_that_changes_its_paths_stays_open():
    """iroh lists none of them for some milliseconds, between the old and the new one."""
    local = [SimpleNamespace(remote_addr="192.168.1.2:1", is_ip=True)]
    other = [SimpleNamespace(remote_addr="192.0.2.7:1", is_ip=True)]

    class Conn:
        def __init__(self, *changes):
            self.changes, self.closed = list(changes), None

        def paths(self):
            return self.changes.pop(0) if len(self.changes) > 1 else self.changes[0]

        def close_reason(self):
            return self.closed

        def close(self, code, reason):
            self.closed = code

    async def lost(conn, within=0.5):
        async with asyncio.timeout(within):
            await route.lost(conn, lambda path: path == "lan_direct")

    conn = Conn(local, [], local)
    with pytest.raises(TimeoutError):
        asyncio.run(lost(conn))
    assert conn.closed is None
    conn = Conn(local, [], other)
    asyncio.run(lost(conn, within=30))
    assert conn.closed == 0


def test_a_policy_this_peer_cannot_enforce_is_refused_before_there_is_an_endpoint(tmp_path):
    with pytest.raises(ValueError):
        asyncio.run(Peer.open(tmp_path / "home", route_policy="local_only"))
    assert not (tmp_path / "home").exists()


def header(data: bytes) -> Header:
    return asyncio.run(read_header(reader(data)))


def test_data_header():
    want = Header(DATA["transfer_id"], DATA["item_id"], 0, 5)
    assert header(bytes.fromhex(DATA["header_hex"])) == want
    assert want.encode().hex() == DATA["header_hex"]
    unknown = want._replace(body_len=None)
    assert unknown.encode()[-8:] == b"\xff" * 8
    assert header(unknown.encode()) == unknown


@cases(DATA["bad_headers"])
def test_bad_data_header(case):
    if case["name"] == "a flag":
        # Bad unless both peers list `x-compress-zstd` (§11.6), which the receiver of the
        # transfer checks: the scenario `header_a_flag`.
        assert header(bytes.fromhex(case["stream_hex"])).zstd
        return
    with pytest.raises(Malformed):
        header(bytes.fromhex(case["stream_hex"]))


def test_paths():
    def fine(path, kind="file", limits=hello.OURS):
        return offer.acceptable({"kind": kind, "path": path}, limits)

    # Windows drops the dots at the end of a name.
    assert all(fine(path) for path in PATHS["fine"] if path != "...")
    assert not any(map(fine, PATHS["refused"]))
    assert not fine("x" * 256, limits=hello.OURS | {"max_path_bytes": 255})
    assert not fine("a", "unknown")


def test_contradictions():
    for key, wrong in ("contradictions", True), ("no_contradictions", False):
        for pair in PATHS[key]:
            items = [{"kind": kind, "path": path} for kind, path in pair]
            assert offer.contradicts_itself(items) == wrong, pair
            assert offer.contradicts_itself(items[::-1]) == wrong, pair


@pytest.mark.parametrize("pair", PATHS["same_place"] + PATHS["file_and_folder"], ids=ascii)
@pytest.mark.parametrize("turn", [1, -1])
def test_two_names_for_one_place(tmp_path, pair, turn):
    paths = pair[::turn]
    for n, name in enumerate(rules.without_clashes(paths)):
        part = tmp_path / f"part{n}"
        part.write_text(paths[n], "utf-8")
        shared.Peer._move(part, tmp_path, name)
    saved = [p.read_text("utf-8") for p in tmp_path.rglob("*") if p.is_file()]
    assert sorted(saved) == sorted(paths)


def test_chosen_names(tmp_path):
    for number, case in enumerate(PATHS["roots"]):
        chosen = [tmp_path / str(number) / name for name in case["chosen"]]
        for path in chosen:
            (path.parent if path.suffix else path).mkdir(parents=True, exist_ok=True)
            if path.suffix:
                path.touch()
        items, _ = shared.collect(chosen)
        assert [i["path"] for i in items] == case["offered"]


def test_a_name_that_is_not_unicode_is_reported(tmp_path, monkeypatch):
    # What Python makes of such bytes on POSIX, and of half a surrogate pair on Windows.
    names = [bytes.fromhex(h).decode("utf-8", "surrogateescape") for h in PATHS["not_unicode_hex"]]
    for name in names:
        monkeypatch.setattr(os, "walk", lambda path, name=name: [(path, [], [name])])
        with pytest.raises(ValueError, match="not Unicode"):
            shared.collect([tmp_path])


def test_a_path_too_long_for_windows():
    for prefix in "", "\\\\?\\":
        assert not [c for c in PATHS["windows_fits"] if rules.too_long(prefix + c["root"], c["path"])]
        assert all(rules.too_long(prefix + c["root"], c["path"]) for c in PATHS["windows_too_long"])


def lead(at, to):
    """A folder that leads elsewhere. A junction needs no rights, unlike a symlink."""
    if os.name == "nt":
        subprocess.run(["cmd", "/c", "mklink", "/J", at, to], check=True, capture_output=True)
    else:
        at.symlink_to(to)


def test_no_link_leads_outside(tmp_path):
    root, outside = tmp_path / "root", tmp_path / "outside"
    root.mkdir()
    outside.mkdir()
    lead(root / "docs", outside)
    part = root / "part"
    part.write_text("x")
    shared.Peer._move(part, root, "docs/a")
    assert (root / "docs (2)" / "a").read_text() == "x"
    lead(root / rules.PARTIALS, outside)
    with pytest.raises(OSError):
        shared.partials_in(root)
    (outside / "a").write_text("secret")
    with pytest.raises(OSError):
        shared.still_there(root / "docs" / "a")
    assert os.listdir(outside) == ["a"]


@pytest.mark.skipif(os.name != "nt" and sys.platform != "darwin", reason="no download mark")
def test_a_file_is_marked(tmp_path):
    def check(file):
        if os.name == "nt":
            with open(f"{file}:Zone.Identifier") as stream:
                assert "ZoneId=3" in stream.read()
        else:
            mark = subprocess.check_output(["/usr/bin/xattr", "-p", "com.apple.quarantine", file])
            assert mark.startswith(b"0081;")

    part = tmp_path / "part"
    part.write_text("x")
    seen = []

    def before(target):
        assert not target.exists()
        check(part)
        seen.append(target)

    shared.Peer._move(part, tmp_path, "setup.exe", before)
    assert seen == [tmp_path / "setup.exe"]
    check(seen[0])


@pytest.mark.skipif(os.name != "nt", reason="the mark of Windows")
def test_only_a_disk_without_streams_allows_an_unmarked_file(tmp_path, monkeypatch):
    def denied(file, *args):
        if str(file).endswith(":Zone.Identifier"):
            raise PermissionError
        return open(file, *args)

    monkeypatch.setattr(shared, "open", denied, raising=False)
    part = tmp_path / "part"
    part.write_text("x")
    with pytest.raises(PermissionError):  # this disk has streams
        shared.Peer._move(part, tmp_path, "setup.exe")
    monkeypatch.setattr(ctypes.windll.kernel32, "GetVolumeInformationByHandleW", lambda *_: False)
    with pytest.raises(PermissionError):  # unknown disk
        shared.Peer._move(part, tmp_path, "setup.exe")
    assert not (tmp_path / "setup.exe").exists()
    monkeypatch.setattr(ctypes.windll.kernel32, "GetVolumeInformationByHandleW", lambda *_: True)
    with pytest.warns(UserWarning, match="setup.exe"):  # known disk with no streams
        shared.Peer._move(part, tmp_path, "setup.exe")
    assert (tmp_path / "setup.exe").read_text() == "x"


@pytest.mark.parametrize("policy", ["default", "error"])
def test_each_unmarked_file_is_told(tmp_path, monkeypatch, policy):
    monkeypatch.setattr(shared, "mark", lambda file: False)
    with warnings.catch_warnings(record=True) as told:
        warnings.simplefilter(policy)
        for value in ("x", "x", "y"):
            if value == "y":
                (tmp_path / "a.exe").unlink()
            (tmp_path / "part").write_text(value)
            shared.Peer._move(tmp_path / "part", tmp_path, "a.exe")
    assert (tmp_path / "a.exe").read_text() == "y"
    assert (tmp_path / "a (2).exe").read_text() == "x"
    assert len(told) == 3
    for notice, name in zip(told, ("a.exe", "a (2).exe", "a.exe"), strict=True):
        assert name in str(notice.message)


def test_a_message_that_is_not_saved_leaves_no_draft(tmp_path, monkeypatch):
    def denied(file):
        raise PermissionError

    monkeypatch.setattr(shared, "mark", denied)
    saved = shared.Peer.__new__(shared.Peer)._save_inline(tmp_path, {"kind": "text", "text": "secret"}, None)
    assert saved == ("failed", "not_saved")
    assert [file for file in tmp_path.rglob("*") if file.is_file()] == []


@pytest.mark.skipif(os.name != "posix", reason="Windows renames the file in one step")
@pytest.mark.parametrize("operation", ["link", "unlink"])
def test_a_message_is_saved_when_it_gets_its_final_name(tmp_path, monkeypatch, operation):
    target = tmp_path / "message.txt"
    original = getattr(os, operation)

    def refuse_once(source, *args):
        monkeypatch.setattr(os, operation, original)
        if operation == "unlink":
            assert target.samefile(source)
        raise PermissionError

    monkeypatch.setattr(os, operation, refuse_once)
    saved = Peer.__new__(Peer)._save_inline(tmp_path, {"kind": "text", "text": "hello"}, None)
    assert getattr(os, operation) is original
    if operation == "link":
        assert saved == ("failed", "not_saved")
        assert not target.exists()
    else:
        assert saved == ("saved",)
        assert target.read_text() == "hello"
    assert not list((tmp_path / rules.PARTIALS).iterdir())


def failing(code):
    def fsetxattr(*_):
        ctypes.set_errno(code)
        return -1

    return fsetxattr


def test_the_mark_of_macos():
    written = []
    assert shared.quarantine(7, lambda *args: written.append(args) or 0)
    [(fd, name, value, size, position, options)] = written
    assert (fd, name, size, position, options) == (7, b"com.apple.quarantine", len(value), 0, 0)
    assert value.startswith(b"0081;")
    with pytest.raises(OSError) as failed:
        shared.quarantine(7, failing(errno.EIO))  # the disk has a place: the file is not saved
    assert failed.value.errno == errno.EIO
    if errno.EOPNOTSUPP != errno.ENOTSUP:  # different on macOS
        with pytest.raises(OSError):
            shared.quarantine(7, failing(errno.EOPNOTSUPP))
    assert not shared.quarantine(7, failing(errno.ENOTSUP))  # it has none


def test_token_proofs():
    tokens = json.loads((FOLDER / "tokens-v2.json").read_text("utf-8"))
    secret = rules.token_secret(tokens["token"])
    assert token.token_id(secret) == tokens["token_id"]
    fields = "challenge issuer holder direction operation stream_id transfer_id".split()
    assert all(token.mac(secret, *(c[k] for k in fields)) == c["mac"] for c in tokens["proofs"])
    assert all(token.mac(secret, *(c[k] for k in fields)) != c["mac"] for c in tokens["wrong"])
    first = tokens["proofs"][0]
    plain = [first[k] for k in ("challenge", "issuer", "holder")]
    message = {"type": first["operation"], "transfer_id": first["transfer_id"]}
    assert token.auth(tokens["token"], *plain, True, 0, message)["mac"] == first["mac"]


# --- offers in pages (§6.5) ---


def take(offers) -> list[dict]:
    """What a receiver does with the pages of an offer."""
    offers = [parse(o) for o in offers]
    items = offers[0]["items"]
    if "manifest" in offers[0]:
        intake = Intake(offers[0]["manifest"])
        items = [item for page in offers for item in intake.page(page)]
        intake.finish()
    if offer.contradicts_itself(items):
        raise Invalid
    return items


@cases(MANIFESTS["valid"])
def test_manifests(case):
    for size, offers in case["offers"].items():
        assert take(offers) == without_nulls(case["items"])
        mine = {"type": "offer", "transfer_id": offers[0]["transfer_id"], "items": case["items"][::-1]}
        limits = hello.OURS | {"max_items_per_page": int(size)}
        assert Paged(mine, limits).messages == offers


@cases(MANIFESTS["invalid"])
def test_bad_manifests(case):
    with pytest.raises(Invalid):
        take(case["offers"])


def many(count) -> dict:
    items = [{"id": f"{n:03}", "kind": "dir", "path": str(n)} for n in range(count)]
    out = {"type": "offer", "transfer_id": "t", "delivery_id": "d", "items": items}
    Paged(out, hello.OURS)
    return out


def test_a_result_counts_only_from_a_good_page():
    sent = many(10)
    digest, limits = sent["manifest"]["snapshot_blake3"], hello.OURS | {"max_items_per_page": 4}
    saved = [{"id": i["id"], "status": "saved"} for i in sent["items"]]
    head = {"type": "complete", "transfer_id": "t"}

    def count(change) -> int:
        pages = json.loads(json.dumps(answer(head, saved, "d", digest, limits)))
        change(pages)
        gathered, last = Gathered(sent, every=True), False
        try:
            for page in pages:
                last = gathered.add(parse(page))
        except Malformed:
            assert not last
        assert last == (len(gathered.entries) == 10)
        return len(gathered.entries)

    assert count(lambda p: None) == 10
    assert count(lambda p: p.pop(1)) == 4
    assert count(lambda p: p[1]["items"].pop(0)) == 4
    assert count(lambda p: p[2]["items"].pop()) == 8
    assert count(lambda p: p[1].update(snapshot_blake3="00" * 32)) == 4
    assert count(lambda p: p[1].update(total_pages=2)) == 4


def test_a_status_in_pages_names_every_item(tmp_path):
    class Receiver:
        store, _locks = shared.Store(tmp_path), {}
        _remembered, _remember = shared.Peer._remembered, shared.Peer._remember
        _lock, _runs = shared.Peer._lock, shared.Peer._runs

    peer, sent = Receiver(), many(10)
    marks = {i["id"]: ["", None] for i in sent["items"]}
    peer._remember("p", "d", "here", marks, sent["manifest"]["snapshot_blake3"])  # ty: ignore[invalid-argument-type]
    for item in sent["items"][:9]:
        peer.store.append("deliveries", ["p", "d"], {"id": item["id"], "status": "saved"})
    limits = hello.OURS | {"max_items_per_page": 4}
    pages = receive.delivery_status(peer, "p", "d", limits)
    gathered = Gathered(sent, every=True)
    assert [gathered.add(parse(page)) for page in pages] == [False, False, True]
    assert [i["status"] for i in gathered.entries] == ["saved"] * 9 + ["unknown"]
    assert receive.delivery_status(peer, "p", "e", limits)[0]["state"] == "unknown"


# --- links (§10.1) ---


def hints(link) -> dict:
    return {k: vars(link)[k] for k in ("relays", "addrs", "hosts")}


@cases(LINKS["valid"])
def test_link(case):
    link = links.parse(case["link"])
    assert vars(link) == {k: v for k, v in case.items() if k != "link"}
    assert links.parse(links.write(link)) == link


@cases(LINKS["invalid"])
def test_bad_link(case):
    with pytest.raises(ValueError):
        links.parse(case["link"])


@cases(LINKS["qr"])
def test_link_for_a_qr_code(case):
    link = links.parse(case["link"])
    assert links.write(link) == case["link"]
    assert links.qr(link) == case["qr"]
    assert case["qr"] is None or len(case["qr"]) <= links.QR_BYTES


@pytest.mark.parametrize("case", LINKS["routes"], ids=lambda c: c["policy"])
def test_hints_that_a_policy_allows(case):
    link = links.allowed(links.parse(case["link"]), route.POLICIES[case["policy"]])
    assert hints(link) == {k: case[k] for k in ("relays", "addrs", "hosts")}


def test_a_link_leaves_out_what_no_reader_takes():
    bare = links.write(links.parse("peerdrop://v2/" + "ab" * 32))
    mine = links.parse(bare)
    mine.relays, mine.hosts = ["http://relay.example/"], ["192.0.2.7:4000"]
    mine.addrs = ["[fe80::1%eth0]:4000"]
    assert links.write(mine) == links.qr(mine) == bare


@pytest.mark.parametrize("policy", route.POLICIES)
def test_a_name_is_looked_up_only_if_the_policy_allows(policy, monkeypatch):
    asked = []

    async def getaddrinfo(self, name, port, **kw):
        asked.append(name)
        if name == "gone.example":
            raise OSError
        return [(0, 0, 0, "", ("192.168.1.9", port)), (0, 0, 0, "", ("2001:db8::9", port, 0, 0))]

    monkeypatch.setattr(asyncio.BaseEventLoop, "getaddrinfo", getaddrinfo)
    names = ["gone.example:1", "nas.example:4000"]
    link = links.Link("ab" * 32, "push", [], ["192.168.1.5:1"], None, names)
    got = asyncio.run(links.reachable(link, route.POLICIES[policy]))
    looks = policy in ("auto", "direct_only")
    assert asked == (["gone.example", "nas.example"] if looks else [])
    found = ["192.168.1.9:4000", "[2001:db8::9]:4000"] if looks else []
    assert got.addrs == ["192.168.1.5:1", *found]

    # A sender goes by the policy its peer was opened with.
    asked.clear()
    dialled = []

    async def connect(link, alpn):
        dialled.extend(link.addrs)
        raise Lost

    peer = SimpleNamespace(route_policy=policy, _connect=connect, _wishes=Stops, metadata=set())
    asyncio.run(push(peer, link, [], text="hello"))
    assert asked == (["gone.example", "nas.example"] if looks else [])
    assert dialled == got.addrs


@pytest.mark.parametrize("halt", ["pause", "cancel"])
@pytest.mark.parametrize("control", [4096, 65_536])
def test_a_long_selection_goes_in_frames_that_fit(halt, control):
    ids, limits = frozenset(f"{n:064}" for n in range(10_000)), frames.FrameLimits(2_097_152, control)
    said = Stop(halt, ids, "internal").messages("t" * 64, limits)
    assert len(said) >= 10_000 * 67 // control
    heard = [read(frames.encode(m, limits), limits)["item_ids"] for m in said]
    assert sorted(id for part in heard for id in part) == sorted(ids)  # each one once


def test_a_large_tree_is_told_of_four_times_a_second_at_most(monkeypatch):
    now = 100.0
    monkeypatch.setattr("peerdrop_py.v2.pause.time.monotonic", lambda: now)
    board, said = Board("t"), []
    for step in range(100):  # 10 s
        now = 100 + step / 10
        for item in range(200):
            board.moved(str(item), step)
        said.append(board.next())
    said = [parse(m) for m in said if m]
    assert 30 <= len(said) <= 40 and all(len(m["items"]) == 64 for m in said)


def test_only_growing_numbers_within_the_item_count():
    told = Told({"1": 10})
    totals = []
    for id, verified in [("1", 4), ("1", 4), ("1", 3), ("1", 11), ("1", 12), ("9", 5)]:
        told.hear({"items": [{"id": id, "phase": "verifying_existing", "bytes_verified": verified}]})
        totals.append(told.total)
    assert totals == [4, 4, 4, 10, 10, 10]


def test_a_paused_connection_closes_once_control_may_not_stay_either():
    """§5.2 step 3: the pause goes on the control path. Once that is gone too, nothing waits."""
    relay = [SimpleNamespace(remote_addr="relay", is_ip=False)]
    wished, control = [], [True]

    class Conn:
        closed = None

        def paths(self):
            return relay

        def close_reason(self):
            return self.closed

        def close(self, code, reason):
            self.closed = code

    routes = SimpleNamespace(control_on=lambda path: control[0])
    wishes = SimpleNamespace(add=wished.append)

    async def go():
        conn = Conn()
        watching = asyncio.create_task(route.lost(conn, lambda path: False, (routes, wishes)))
        while not wished:
            await asyncio.sleep(0.01)
        assert [w.halt for w in wished] == ["pause"] and conn.closed is None
        control[0] = False
        async with asyncio.timeout(1):
            await watching
        assert conn.closed == 0

    asyncio.run(go())


@pytest.mark.parametrize("moves", [False, True])
def test_progress_alone_does_not_keep_an_item_waiting(monkeypatch, moves):
    """§3.4 on a clock of the test's own: `progress` every 30 s ends after 10 min without a change
    in any item (#61). An item that changes every 59 s keeps waiting, and a minute of silence still
    ends it."""
    from peerdrop_py.v2 import session

    clock = [0.0]

    async def sleep(seconds):
        clock[0] += seconds

    monkeypatch.setattr(session, "time", SimpleNamespace(monotonic=lambda: clock[0]))
    monkeypatch.setattr(session, "asyncio", SimpleNamespace(sleep=sleep))
    items = (lambda: min(30, int(clock[0] // 59))) if moves else (lambda: 0)
    life = (lambda: 0) if moves else (lambda: int(clock[0] // 30))
    asyncio.run(session.stalled(items, life, lambda: 60))
    assert clock[0] == (30 * 59 + 60 if moves else 600)


METADATA = json.loads((FOLDER / "metadata-v2.json").read_text("utf-8"))


def test_link_targets():
    for path, target in METADATA["targets"]["fine"]:
        assert rules.link_target(path, target, 1024), (path, target)
    for path, target, _ in METADATA["targets"]["refused"]:
        assert not rules.link_target(path, target, 1024), (path, target)
    for chain in METADATA["chains"]:
        for path, target in chain["links"]:
            assert rules.link_target(path, target, 1024) == (path not in chain["refused"]), path


def test_execute_bits():
    for sent, kept in METADATA["exec"]:
        assert rules.executable(int(sent, 8)) == int(kept, 8)


@cases(METADATA["malformed_items"])
def test_malformed_metadata_items(case):
    with pytest.raises(Malformed):
        parse({"type": "offer", "transfer_id": "t", "items": [case["item"]]})


@cases(METADATA["well_formed_items"])
def test_well_formed_metadata_items(case):
    parse({"type": "offer", "transfer_id": "t", "items": [case["item"]]})


@cases(METADATA["offers"]["malformed"])
def test_malformed_metadata_offers(case):
    with pytest.raises(Malformed):
        parse(case["offer"])


@cases(METADATA["offers"]["well_formed"])
def test_metadata_offers_skip_one_item(case):
    items = parse(case["offer"])["items"]
    skipped = [i["id"] for i in items if not offer.acceptable(i, {"max_path_bytes": 1024})]
    assert skipped == case["skipped"]


def test_metadata_items_need_their_capability():
    link = {"id": "1", "kind": "x-symlink", "path": "a/l", "x-target": "b"}
    runs = {"id": "2", "kind": "file", "path": "a/f", "x-exec": True}
    for item, name in (link, "x-symlink"), (runs, "x-exec-mode"):
        assert messages.needs(parse({"type": "offer", "transfer_id": "t", "items": [item]})) == [name]


@pytest.mark.skipif(os.name != "nt", reason="a junction is Windows'")
def test_a_folder_that_leads_back_into_itself_is_left_out(tmp_path):
    trip = tmp_path / "trip"
    trip.mkdir()
    (trip / "a").write_text("x")
    subprocess.run(["cmd", "/c", "mklink", "/J", str(trip / "loop"), str(trip)], check=True, capture_output=True)
    for keep in (), ("x-symlink", "x-exec-mode"):
        left_out = []
        items, _ = shared.collect([trip], keep=keep, left_out=left_out)
        assert [i["path"] for i in items] == ["trip/a"]
        assert left_out == [trip / "loop"]


@pytest.mark.skipif(os.name == "nt", reason="POSIX links, pipes and modes")
def test_what_a_sender_keeps_and_leaves_out(tmp_path, monkeypatch):
    import socket

    trip = tmp_path / "trip"
    trip.mkdir()
    (trip / "a").write_text("x")
    (trip / "a").chmod(0o755)
    for name, target in (
        ("same", "a"),
        ("back", ".."),
        ("self", "."),
        ("up", "../../x"),
        ("abs", "/etc"),
        ("chain", "back/../x"),
    ):
        os.symlink(target, trip / name)
    os.mkfifo(trip / "fifo")
    listener = socket.socket(socket.AF_UNIX)
    # By a name relative to the folder: macOS takes no socket path over 104 bytes, and tmp_path is long there.
    monkeypatch.chdir(trip)
    listener.bind("socket")
    try:
        left_out = []
        items, _ = shared.collect([trip], left_out=left_out)
        assert [(i["path"], "x-exec" in i) for i in items] == [("trip/a", False)]
        assert len(left_out) == 8
        left_out = []
        items, _ = shared.collect([trip], keep=("x-symlink", "x-exec-mode"), left_out=left_out)
        assert {i["path"]: i.get("x-target", i.get("x-exec")) for i in items} == {
            "trip/a": True, "trip/same": "a",
        }  # fmt: skip
        # `back` -> `..` would lead out of `trip`, to what the person did not choose.
        assert sorted(p.name for p in left_out) == ["abs", "back", "chain", "fifo", "self", "socket", "up"]
    finally:
        listener.close()


def test_a_folder_of_only_what_is_left_out_goes_as_an_empty_folder(tmp_path):
    trip = tmp_path / "trip"
    (trip / "only").mkdir(parents=True)
    gone = trip / "only" / "gone"
    if os.name == "nt":  # a junction: a link to a folder, not offered without x-symlink
        subprocess.run(["cmd", "/c", "mklink", "/J", str(gone), str(tmp_path)], check=True, capture_output=True)
    else:
        os.mkfifo(gone)
    left_out = []
    items, _ = shared.collect([trip], left_out=left_out)
    assert [(i["path"], i["kind"]) for i in items] == [("trip/only", "dir")]
    assert left_out == [gone]
