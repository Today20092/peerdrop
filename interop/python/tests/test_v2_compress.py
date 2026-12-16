"""Compression (§11.6): the streams of compress-v2.json, which the Rust crate takes too, a zip bomb
that fails at once in bounded memory, and transfers with it on and off."""

import json
import os
import struct
import tracemalloc
from types import SimpleNamespace

import pytest
from blake3 import blake3
from peerdrop_py import rules
from peerdrop_py.rules import ItemFailed, Malformed
from peerdrop_py.v2 import capability, hello, packed, send
from peerdrop_py.v2.data import read_header
from test_fixtures import FOLDER, cases
from test_peer import run
from test_v2_receipt import Devices

ALL = json.loads((FOLDER / "compress-v2.json").read_text("utf-8"))
needs_zstd = pytest.mark.skipif(packed.zstd is None, reason="this Python has no zstd")


def reader(stream: bytes):
    async def read(n):
        nonlocal stream
        data, stream = stream[:n], stream[n:]
        return data

    return read


async def take(stream: bytes, item: dict, asked: int, have: bytes) -> tuple[str, bytes]:
    """What a receiver that holds `have` makes of `stream`: its result, and the file."""
    read = reader(stream)
    header = await read_header(read)
    if header.offset not in (0, asked):
        return "not_received", b""
    start = have[: header.offset]
    hasher, out = blake3(start), bytearray(start)
    try:
        await rules.read_file_body(read, header.body_len, item, header.offset, hasher, out.extend, packed.unpack)
    except ItemFailed as e:
        return e.reason, b""
    return "saved", bytes(out)


@needs_zstd
@cases(ALL["cases"])
def test_packed_streams(case):
    whole = bytes.fromhex(case["whole_hex"])
    item = {"id": "1", "size": case["offered_size"]}
    got = run(take(bytes.fromhex(case["stream_hex"]), item, case["accepted_offset"], whole))
    assert got[0] == case["result"]
    if got[0] == "saved":
        assert got[1] == whole


@cases(ALL["bad_headers"])
def test_bad_packed_headers(case):
    with pytest.raises(Malformed):
        run(read_header(reader(bytes.fromhex(case["stream_hex"]))))


@needs_zstd
def test_a_zip_bomb_of_4_gib_fails_at_once_in_bounded_memory():
    blocks = 32 * 1024
    bomb = b"\x28\xb5\x2f\xfd\x00" + bytes([(17 - 10) << 3])
    bomb += b"".join(struct.pack("<I", 128 * 1024 << 3 | 1 << 1 | (n == blocks - 1))[:3] + b"\0" for n in range(blocks))
    stream = bomb + blake3(b"hello").digest()
    tracemalloc.start()
    try:
        with pytest.raises(ItemFailed, match="not_received"):
            run(packed.unpack(reader(stream), 5, blake3(), lambda data: None))
        _, peak = tracemalloc.get_traced_memory()
    finally:
        tracemalloc.stop()
    assert peak < len(stream) + 4 * packed.PIECE


def test_it_is_listed_only_when_on_and_possible():
    assert capability.X_COMPRESS_ZSTD not in hello.ours()["capabilities"]
    listed = capability.X_COMPRESS_ZSTD in hello.ours(compress=True)["capabilities"]
    assert listed == (packed.zstd is not None)


def text(length):
    line = b"2026-12-15 07:13:00 INFO peerdrop: a line of a log that repeats\n"
    return (line * (length // len(line) + 1))[:length]


@needs_zstd
@pytest.mark.parametrize("on", [(True, True), (True, False), (False, True)])
def test_files_arrive_whole(tmp_path, monkeypatch, on):
    """Packed only when both list it; whole either way."""
    files = {
        "log.txt": text(3 << 20),
        "noise.bin": os.urandom(1 << 20),
        "packed.zip": text(1 << 20),
        "empty.txt": b"",
        "tiny.txt": b"hi",
    }
    packs = []
    monkeypatch.setattr(
        packed.Pack,
        "__init__",
        lambda self, length, init=packed.Pack.__init__: (packs.append(length), init(self, length))[1],
    )

    async def go():
        async with Devices(tmp_path) as d:
            for name, data in files.items():
                (tmp_path / "src" / name).write_bytes(data)
            d.a.compress, d.b.compress = on
            got = await d.push(*files)
            assert set(got.values()) == {"saved"}
        for name, data in files.items():
            assert (tmp_path / "in" / name).read_bytes() == data

    run(go())
    assert packs == ([3 << 20] if all(on) else [])


@needs_zstd
def test_packed_streams_through_the_receiver(tmp_path, monkeypatch):
    """The receiver goes on from a part with a packed rest, keeps nothing of a packed stream cut
    short, and refuses one without `x-compress-zstd`."""
    data = text(1 << 20)
    inbox = tmp_path / "in"

    async def go():
        async with Devices(tmp_path) as d:
            path = tmp_path / "src" / "log.txt"
            path.write_bytes(data)
            d.a.compress = True

            async def short(self, stream, *_):
                await stream.write_all(data[:100_000])
                raise OSError("cut")

            with monkeypatch.context() as m:
                m.setattr(send.Sending, "_send_body", short)  # a plain first attempt, cut short
                out = await send.push(d.b, d.link, [path], delivery="rest")
            assert out["items"][0]["status"] != "saved"
            d.b.compress = True
            out = await send.push(d.b, d.link, [path], delivery="rest")
            assert out["items"][0]["status"] == "saved" and out["resumed"] == {"1": 100_000}
            assert (inbox / "log.txt").read_bytes() == data
            (inbox / "log.txt").unlink()

            with monkeypatch.context() as m:
                m.setattr(packed.Pack, "end", lambda self: b"")  # the frame never ends
                out = await send.push(d.b, d.link, [path], delivery="cut")
            assert out["items"][0]["status"] != "saved"
            assert not [p for p in inbox.rglob("*") if p.is_file()]

            d.a.compress = False
            with monkeypatch.context() as m:
                # The sender packs as if both had listed it.
                m.setattr(
                    send,
                    "capability",
                    SimpleNamespace(**(vars(capability) | {"X_COMPRESS_ZSTD": capability.ours()[0]})),
                )
                out = await send.push(d.b, d.link, [path], delivery="unlisted")
            assert out["items"][0]["status"] != "saved"
            assert not (inbox / "log.txt").exists()

    run(go())
