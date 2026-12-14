"""The v2 vectors of the baseline against the wire rules of `peerdrop_py.v2`."""

import asyncio
import json
import struct
from types import SimpleNamespace

import pytest
from peerdrop_py.peer import Peer
from peerdrop_py.rules import Lost, Malformed
from peerdrop_py.v2 import answers, capability, frames, hello, identity, messages, offer, route
from peerdrop_py.v2 import link as links
from peerdrop_py.v2.data import Header, read_header
from peerdrop_py.v2.negotiated import Negotiated, Unsupported
from peerdrop_py.v2.send import push
from test_fixtures import FOLDER, cases, reader

CONTROL, DATA, LIMITS, PATHS, HELLO, PRINTS, ROUTES, LINKS = (
    json.loads((FOLDER / f"{n}-v2.json").read_text("utf-8"))
    for n in ("control", "data", "limits", "paths", "hello", "fingerprints", "routes", "links")
)
OURS = hello.frame_limits(hello.OURS)
# What the baseline does not have (§4.3).
TYPES = {"profile", "manifest_ack", "fetch", "range_request", "pause", "delivery_check", "delivery_status"}  # fmt: skip
FIELDS = {"manifest", "page_index", "first_item", "snapshot_blake3", "total_pages", "item_ids"}


def read(frame: bytes, limits=OURS) -> dict:
    payload = asyncio.run(frames.read_frame(reader(frame), lambda: max(limits)))
    return messages.decode(payload, limits)


def parse(message) -> dict:
    return messages.decode(json.dumps(message).encode(), OURS)


def without_nulls(value):
    if isinstance(value, dict):
        kept = {k: v for k, v in value.items() if v is not None and "later" not in k}
        return {k: without_nulls(v) for k, v in kept.items()}
    return [without_nulls(v) for v in value] if isinstance(value, list) else value


@cases(CONTROL["valid"])
def test_valid(case):
    message, frame = case["message"], bytes.fromhex(case["frame_hex"])
    ranges = any(i.get("ranges") for i in message.get("items") or ())
    if message["type"] in TYPES or ranges or any(message.get(f) is not None for f in FIELDS):
        with pytest.raises(Malformed):
            read(frame)
        return
    got = read(frame)
    assert read(frames.encode(got, OURS)) == got
    # Codes and kinds of a later version read as their fallback.
    later = "later" in json.dumps(message) or "unknown" in case["name"] or "paused" in case["name"]
    assert later or got == without_nulls(message)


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
    if case["message"]["type"] == "offer" and case["result"] == "token_invalid":
        # Known, so that it can be answered: never as an offer without it.
        assert "auth" in parse(case["message"])
    else:  # a `fetch` has no answer either, as nothing can be fetched
        with pytest.raises(Malformed):
            parse(case["message"])


@cases(CONTROL["too_long"])
def test_a_long_frame_fails_on_its_length(case):
    allowed = case["allowed"]
    with pytest.raises(Malformed, match="too long"):  # and not for what is missing after it
        read(bytes.fromhex(case["prefix_hex"]), frames.FrameLimits(allowed, 4096))
    with pytest.raises(Malformed, match="inside a frame"):
        read(struct.pack(">I", allowed), frames.FrameLimits(allowed, 4096))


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
    sides = [
        hello.OURS | ({name: case[side]} if case[side] is not None else {})
        for side in ("one", "other")
    ]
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


def test_a_session_waits_only_so_long_for_a_path():
    class Conn:
        def paths(self):
            return []

    assert not asyncio.run(route.reached(Conn(), 0.05, lambda _: True))


def test_a_connection_without_an_allowed_path_is_closed_at_once():
    class Conn:
        closed = None

        def paths(self):
            return [SimpleNamespace(remote_addr="192.0.2.7:1", is_ip=True)]

        def close_reason(self):
            return self.closed

        def close(self, code, reason):
            self.closed = code

    async def lost(conn, allowed):
        async with asyncio.timeout(0.3):
            await route.lost(conn, allowed)

    conn = Conn()
    with pytest.raises(TimeoutError):
        asyncio.run(lost(conn, lambda path: path == "other_direct"))
    asyncio.run(lost(conn, lambda path: path == "lan_direct"))
    assert conn.closed == 0
    with pytest.raises(TimeoutError):  # it ended for another reason
        asyncio.run(lost(conn, lambda path: False))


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


@pytest.mark.parametrize(
    "one, other, wrong",
    [
        (("file", "a"), ("file", "a"), True),
        (("file", "a"), ("file", "a/b"), True),
        (("dir", "x/a/b"), ("file", "x/a"), True),
        (("dir", "a"), ("file", "a/b"), False),
        (("file", "a"), ("file", "A"), False),
        (("file", "a"), ("file", "ab/c"), False),
    ],
)
def test_contradictions(one, other, wrong):
    items = [{"kind": kind, "path": path} for kind, path in (one, other)]
    assert offer.contradicts_itself(items) == wrong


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

    peer = SimpleNamespace(route_policy=policy, _connect=connect)
    asyncio.run(push(peer, link, [], text="hello"))
    assert asked == (["gone.example", "nas.example"] if looks else [])
    assert dialled == got.addrs
