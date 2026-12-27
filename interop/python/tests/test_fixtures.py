"""Every case of the spec's fixtures."""

import asyncio
import io
import json
import os
import struct
from pathlib import Path

import pytest
from blake3 import blake3
from peerdrop_py import rules

PROJECT = Path(__file__).resolve().parents[1]
FOLDER = Path(os.environ.get("PEERDROP_FIXTURES") or PROJECT / "../../docs/protocol/fixtures")
CONTROL, DATA, LINKS, PATHS, TOKENS = (
    json.loads((FOLDER / f"{n}.json").read_text("utf-8")) for n in ("control", "data", "links", "paths", "tokens")
)


def name(case):
    return case.get("name") if isinstance(case, dict) else repr(case)[:30]


def cases(values):
    return pytest.mark.parametrize("case", values, ids=name)


def reader(data: bytes):
    source = io.BytesIO(data)

    async def read(n):
        return source.read(min(n, 7))  # small parts, to cross every boundary

    return read


def read_frame(data: bytes, **kw):
    return asyncio.run(rules.read_message(reader(data), **kw))


@cases(CONTROL["valid"] + CONTROL["same_as"])
def test_control_reads(case):
    assert read_frame(bytes.fromhex(case["frame_hex"])) == case["message"]


@cases(CONTROL["valid"])
def test_control_writes(case):
    frame = rules.encode(case["message"])
    assert read_frame(frame) == case["message"]
    assert json.loads(frame[4:]) == json.loads(bytes.fromhex(case["frame_hex"])[4:])
    assert len(frame) == len(bytes.fromhex(case["frame_hex"]))


@cases(CONTROL["malformed"])
def test_control_malformed(case):
    with pytest.raises(rules.Malformed):
        read_frame(bytes.fromhex(case["frame_hex"]))


def padded(message, length):
    body = json.dumps(message)
    return body.encode() + b" " * (length - len(body))


LONG = {
    "offer, accept, complete and delivery_status": (
        {"type": "accept", "transfer_id": "t", "items": [{"id": "1"}]},
        {"type": "complete", "transfer_id": "t", "items": [{"id": "1", "status": "saved"}]},
        {"type": "delivery_status", "delivery_id": "d", "state": "unknown"},
        {"type": "offer", "protocol": 1, "transfer_id": "t",
         "items": [{"id": "1", "kind": "dir", "path": "a"}]},
    ),
    "every other message": (
        {"type": "probe"}, {"type": "cancel", "transfer_id": "t"},
        {"type": "hello", "protocol": 1, "capabilities": []},
    ),
}  # fmt: skip


@cases(CONTROL["limits"])
def test_control_limits(case):
    largest = case["largest_length"]
    for message in LONG[case["name"]]:
        fits = padded(message, largest)
        assert read_frame(struct.pack(">I", largest) + fits) == message
        with pytest.raises(rules.Malformed):
            read_frame(struct.pack(">I", largest + 1) + fits + b" ")


def test_largest_text():
    def offer(n):
        return rules.encode({"type": "offer", "protocol": 1, "transfer_id": "t",
                             "items": [{"id": "1", "kind": "text", "text": "x" * n}]})  # fmt: skip

    read_frame(offer(CONTROL["largest_text"]))
    with pytest.raises(rules.Malformed):
        read_frame(offer(CONTROL["largest_text"] + 1))


@cases(DATA["cases"])
def test_data_stream(case):
    read = reader(bytes.fromhex(case["stream_hex"]))
    whole = bytes.fromhex(case["whole_hex"])
    item = {"size": case["offered_size"]} if case["offered_size"] is not None else {}

    async def receive():
        transfer, item_id, offset, body_len = await rules.read_data_header(read)
        assert (transfer, item_id, offset) == (DATA["transfer_id"], "1", case["offset"])
        got = bytearray(whole[:offset])
        await rules.read_file_body(read, body_len, item, offset, blake3(bytes(got)), got.extend)
        assert got == whole
        # What the sender writes is the same stream.
        sent = rules.data_header(transfer, item_id, offset, body_len) + whole[offset:]
        assert sent + blake3(whole).digest() == bytes.fromhex(case["stream_hex"])
        return "saved"

    try:
        result = asyncio.run(receive())
    except rules.ItemFailed as failed:
        result = failed.reason
    assert result == case["result"]


def test_resume_digests():
    r = DATA["resume"]
    whole = blake3(b"").digest(length=r["size"])
    assert blake3(whole).hexdigest() == r["blake3"]
    prefix = bytearray(whole[: r["offset"]])
    assert blake3(bytes(prefix)).hexdigest() == r["prefix_blake3"]
    prefix[r["flip"]] ^= 1
    assert blake3(bytes(prefix)).hexdigest() == r["damaged"]


@cases(LINKS["valid"])
def test_link(case):
    link = rules.parse_link(case["link"])
    assert vars(link) == {k: v for k, v in case.items() if k != "link"}
    assert rules.parse_link(rules.format_link(link)) == link


@cases(LINKS["invalid"])
def test_bad_link(case):
    with pytest.raises(ValueError):
        rules.parse_link(case["link"])


@pytest.mark.parametrize("windows", [True, False])
def test_paths(windows):
    for path in PATHS["fine"]:
        assert rules.path_ok(path, windows), path
    for path in PATHS["refused"]:
        assert not rules.path_ok(path, windows), path
    for path in ("a.txt:x", "con", "a/NUL.txt", ".. /a", "a."):
        assert rules.path_ok(path, windows) != windows, path
    assert rules.path_ok("CON .txt", windows) != windows


@cases(PATHS["clash"])
def test_clash(case):
    first, second = rules.without_clashes(case)
    assert first == case[0] and first.casefold() != second.casefold()


@cases(TOKENS["proofs"])
def test_proof(case):
    secret = rules.token_secret(case["token"])
    assert rules.token_id(secret) == case["token_id"]
    mac = rules.token_mac(secret, case["challenge"], case["issuer_peer_id"],
                          case["holder_peer_id"], case["operation"])  # fmt: skip
    assert mac == case["mac"]


@cases(TOKENS["not_tokens"])
def test_not_a_token(case):
    with pytest.raises(ValueError):
        rules.token_secret(case)
