"""Every case of the fixtures that a baseline peer has to know. No network."""

import asyncio
import json
from pathlib import Path

import pytest
from blake3 import blake3
from jsonschema import Draft202012Validator

from peerdrop_lite import link, names, route, wire

DOCS = Path(__file__).resolve().parents[2] / "docs/protocol"
BASELINE = {"probe", "hello", "offer", "accept", "decline", "progress", "cancel", "complete"}


def load(name):
    return json.loads((DOCS / f"fixtures/{name}-v2.json").read_text("utf-8"))


CONTROL, LIMITS, HELLO = load("control"), load("limits"), load("hello")
ROUTES, PATHS, DATA, LINKS = load("routes"), load("paths"), load("data"), load("links")
SCHEMA = Draft202012Validator(json.loads((DOCS / "schema/peerdrop-v2.schema.json").read_text("utf-8")))


def named(cases):
    return pytest.mark.parametrize(
        "case", cases, ids=lambda c: c.get("name", "") if isinstance(c, dict) else ascii(c)[:40]
    )


def taken(message) -> bool:
    try:
        wire.parse(wire.encode(message)[4:])
    except wire.Malformed:
        return False
    return True


def of_a_capability(message) -> bool:
    paged = any(message.get(k) is not None for k in ("manifest", "page_index", "total_pages", "item_ids"))
    items = message.get("items") or []
    return message["type"] not in BASELINE or paged or any(i.get("ranges") for i in items)


@named(CONTROL["valid"])
def test_valid(case):
    assert taken(case["message"]) is not of_a_capability(case["message"])


@named(CONTROL["malformed"])
def test_malformed(case):
    assert not taken(case["message"])


@named(CONTROL["raw"])
def test_raw(case):
    frame = bytes.fromhex(case["frame_hex"])
    assert int.from_bytes(frame[:4]) == len(frame) - 4
    with pytest.raises(wire.Malformed):
        wire.parse(frame[4:])


@pytest.mark.parametrize("case", CONTROL["not_negotiated"], ids=lambda c: c["message"]["type"] + "-" + c["capability"])
def test_not_negotiated(case):
    # An offer with a proof is well formed. Its answer is `token_invalid`, which the kit checks.
    assert taken(case["message"]) is (case["message"]["type"] == "offer" and case["capability"] == "token")


@named(CONTROL["semantic"])
def test_semantic(case):
    """Those that compare an answer with its offer, as the sender does it."""
    from peerdrop_lite.send import Sending, Source

    message = case["message"]
    sending = Sending.__new__(Sending)
    if not case.get("offer"):
        assert not taken(message)
        return
    sending.id, sending.state, sending.by_id = message["transfer_id"], "offered", {}
    for item in case["offer"]["items"]:
        source = Source(item["path"], item["kind"])
        source.id, source.size = item["id"], item.get("size") if item.get("seekable") is not False else None
        sending.by_id[source.id] = source
    with pytest.raises(wire.Malformed):
        sending._handle(wire.parse(wire.encode(message)[4:]))


def test_surrogates_and_numbers():
    good = b'{"type":"probe","x":"\\ud83d\\udcf7 \\\\ud83d","y":5.0,"z":-1,"twice":1,"twice":2}'
    assert wire.parse(good)["type"] == "probe"  # unknown fields may be anything
    for bad in (
        b'{"type":"probe","x":"\\ud83d"}',
        b'{"type":"probe","x":"\\udcf7\\ud83d"}',
        b'{"type":"probe","x":NaN}',
    ):
        with pytest.raises(wire.Malformed):
            wire.parse(bad)


@named(LIMITS["boundaries"])
def test_limits(case):
    message = {"type": "hello", "protocol": 2, "capabilities": [], "limits": case["limits"], "route_policy": "auto"}
    assert taken(message) is case["valid"]


@pytest.mark.parametrize("case", LIMITS["effective"], ids=lambda c: c["limit"])
def test_effective(case):
    name = case["limit"]
    assert wire.effective({name: case["one"]}, {name: case["other"]})[name] == case["effective"]


def test_limits_table():
    for name, row in LIMITS["table"].items():
        low, high, required = wire.BOUNDS[name]
        assert (row["floor"], row["ceiling"], row["optional"]) == (low, high, not required)


@named(CONTROL["too_long"])
def test_too_long(case):
    """Refused on the length alone: the stream has nothing after it."""
    from peerdrop_lite.peer import Control

    class Stream:
        def send(self):
            return None

        def recv(self):
            return self

        async def read_exact(self, count):
            assert count == 4, "it read the payload"
            return bytes.fromhex(case["prefix_hex"])

    control, allowed = Control(Stream()), case["allowed"]
    if case["name"] != "before the limits are known":
        control.limits = {"max_control_bytes": allowed, "max_list_bytes": allowed}
    with pytest.raises(wire.Malformed, match="over the limit"):
        asyncio.run(control.hear(lambda: "list" in case["name"]))


def test_no_capability_is_announced():
    """So none is ever negotiated, whatever the cases of `capabilities` hold for the other peer."""
    from peerdrop_lite.peer import hello

    assert hello()["capabilities"] == []


@named(HELLO["labels"])
def test_labels(case):
    assert link.shown(case["sent"]) == case["show"]


@pytest.mark.parametrize("case", ROUTES["pairs"], ids=lambda c: c["one"] + "-" + c["other"])
def test_routes(case):
    assert route.both(case["one"], case["other"]) == {k: case[k] for k in ("permissions", "control_on", "payload_on")}


@pytest.mark.parametrize("path", PATHS["fine"] + PATHS["refused_on_windows"], ids=lambda p: ascii(p)[:30])
def test_fine_paths(path):
    assert names.is_safe(path)


@pytest.mark.parametrize("path", PATHS["refused"], ids=lambda p: ascii(p)[:30])
def test_refused_paths(path):
    assert not names.is_safe(path)


@pytest.mark.parametrize("path", PATHS["refused_on_windows"], ids=ascii)
def test_windows_names(path):
    parts = names.fitting(path, "C:\\x", windows=True)
    assert "/".join(parts) != path and names.fitting("/".join(parts), "C:\\x", windows=True) == parts


def test_windows_lengths():
    for case in PATHS["windows_fits"]:
        assert "/".join(names.fitting(case["path"], case["root"], windows=True)) == case["path"]
    for case in PATHS["windows_too_long"]:
        assert names.fitting(case["path"], case["root"], windows=True) is None


def test_contradictions():
    for pair in PATHS["contradictions"]:
        assert names.contradiction((path, kind) for kind, path in pair)
    for pair in PATHS["no_contradictions"] + [[("file", a), ("file", b)] for a, b in PATHS["same_place"]]:
        assert not names.contradiction((path, kind) for kind, path in pair)
    for a, b in PATHS["same_place"]:
        assert names.fold(a) == names.fold(b)


@pytest.mark.parametrize("case", PATHS["roots"], ids=lambda c: "-".join(c["chosen"]))
def test_roots(case, tmp_path):
    chosen = [str(tmp_path / c) for c in case["chosen"]]
    found = names.offered_names(chosen, lambda p: "." not in p.rpartition("\\")[2].rpartition("/")[2])
    assert [found[c] for c in dict.fromkeys(chosen)] == case["offered"]


@named(DATA["cases"] + DATA["bad_headers"])
def test_data_headers(case):
    """The header. What follows it is checked over a connection, by the kit."""
    stream, at = bytes.fromhex(case["stream_hex"]), 0

    async def exactly(count):
        nonlocal at
        at += count
        if at > len(stream):
            raise EOFError
        return stream[at - count : at]

    if "result" not in case:
        with pytest.raises(wire.Malformed):
            asyncio.run(wire.read_header(exactly))
        return
    header = asyncio.run(wire.read_header(exactly))
    assert header.encode() == stream[:at] and header.item == DATA["item_id"]


@named([c for c in DATA["cases"] if c["result"] == "saved"])
def test_data_streams_as_sent(case):
    whole, size = bytes.fromhex(case["whole_hex"]), case["offered_size"]
    offsets = {0, case["accepted_offset"]}
    wrote = [
        wire.Header(DATA["transfer_id"], "1", o, None if size is None else size - o).encode()
        + whole[o:]
        + blake3(whole).digest()
        for o in offsets
    ]
    assert bytes.fromhex(case["stream_hex"]) in wrote


@pytest.mark.parametrize("case", LINKS["valid"], ids=lambda c: c["link"][77:])
def test_links(case):
    read = link.parse(case["link"])
    got = {k: list(v) if isinstance(v, tuple) else v for k, v in read._asdict().items()}
    assert got == {k: v for k, v in case.items() if k not in ("link", "name")}
    assert link.parse(str(read)) == read


@named(LINKS["qr"])
def test_links_as_written(case):
    assert str(link.parse(case["link"])) == case["link"]


@named(LINKS["invalid"])
def test_bad_links(case):
    with pytest.raises(link.BadLink):
        link.parse(case["link"])


@pytest.mark.parametrize("case", LINKS["routes"], ids=lambda c: c["policy"])
def test_link_hints(case):
    assert link.hints(link.parse(case["link"]), case["policy"], []) == (case["relays"], case["addrs"], case["hosts"])


@pytest.mark.parametrize("case", load("fingerprints")["cases"], ids=lambda c: c["fingerprint"])
def test_fingerprints(case):
    assert link.fingerprint(case["peer_id"]) == case["fingerprint"]


def test_what_is_sent_passes_the_schema(tmp_path):
    from peerdrop_lite.peer import hello, labels
    from peerdrop_lite.send import sources

    (tmp_path / "a" / "empty").mkdir(parents=True)
    (tmp_path / "a" / "b.txt").write_text("x")
    found, left_out = sources([str(tmp_path / "a")], ("pipe", None))
    assert not left_out and [s.path for s in found] == ["a/b.txt", "a/empty", "pipe"]
    SCHEMA.validate({"type": "offer", "transfer_id": "t", "items": [s.item() for s in found]})
    SCHEMA.validate({"type": "hello", **hello(5, labels())})
