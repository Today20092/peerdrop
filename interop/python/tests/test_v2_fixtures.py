"""The v2 vectors of the baseline against the wire rules of `peerdrop_py.v2`."""

import asyncio
import json
import struct

import pytest
from peerdrop_py.rules import Malformed
from peerdrop_py.v2 import answers, frames, hello, messages, offer
from peerdrop_py.v2.data import Header, read_header
from test_fixtures import FOLDER, cases, reader

CONTROL, DATA, LIMITS, PATHS = (
    json.loads((FOLDER / f"{n}-v2.json").read_text("utf-8"))
    for n in ("control", "data", "limits", "paths")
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
