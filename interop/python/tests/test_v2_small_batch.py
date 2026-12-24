"""Small-file batching (§11.9): vectors from small-batch-v2.json, boundary checks, and live
two-peer transfers with good, corrupted, truncated, duplicate/foreign, oversized, and unnegotiated
mode 2 streams."""

import asyncio
import errno
import json
import os
import struct
import time

import pytest
from blake3 import blake3
from peerdrop_py.rules import Malformed
from peerdrop_py.v2 import batch, capability, frames, hello, send
from peerdrop_py.v2.data import Header, read_header
from peerdrop_py.v2.negotiated import Negotiated
from peerdrop_py.v2.session import Control
from test_fixtures import FOLDER, cases
from test_peer import run
from test_v2_receipt import Devices

ALL = json.loads((FOLDER / "small-batch-v2.json").read_text("utf-8"))


def reader(stream: bytes):
    async def read(n: int) -> bytes:
        nonlocal stream
        data, stream = stream[:n], stream[n:]
        return data

    return read


async def run_batch_vector(case: dict) -> tuple[str, dict[str, str], dict[str, bytes]]:
    """Runs one vector from small-batch-v2.json through `read_header` + `batch.read_batch`."""
    read = reader(bytes.fromhex(case["stream_hex"]))
    header = await read_header(read)
    assert header.mode == 2
    assert header.transfer == ALL["transfer_id"]
    assert header.offset == 0 and header.body_len is None and not header.zstd

    waiting: dict[str, dict] = {}
    stopped: dict[str, int] = {}
    results: dict[str, str] = {}
    saved: dict[str, bytes] = {}
    for item in case["items"]:
        if state := item.get("stopped"):
            results[item["id"]] = state
            if item.get("size") is not None:
                stopped[item["id"]] = item["size"]
        else:
            waiting[item["id"]] = item

    def claim(item_id: str, file_len: int) -> dict | None:
        if item_id in stopped:
            expected_size = stopped.pop(item_id)
            if file_len != expected_size:
                return None
            return {"_drain_id": item_id}
        item = waiting.pop(item_id, None)
        if item is None:
            return None
        ok = (
            batch.eligible(item)
            and not item.get("accepted_offset")
            and not item.get("ranged")
            and file_len == item["size"]
        )
        if not ok:
            results[item_id] = "not_received"
            return None
        return item

    async def take(item: dict, file_len: int) -> bool:
        if "_drain_id" in item:
            return await batch.drain_bytes(read, file_len + 32)
        if save_error := item.get("save_error"):
            results[item["id"]] = save_error
            return await batch.drain_bytes(read, file_len + 32)
        buf = bytearray()
        try:
            computed, trailer = await batch.read_record_body(read, file_len, buf.extend)
        except EOFError:
            results[item["id"]] = "not_received"
            return False
        if computed != trailer or item.get("blake3") not in (None, trailer.hex()):
            results[item["id"]] = "hash_mismatch"
            return True
        saved[item["id"]] = bytes(buf)
        results[item["id"]] = "saved"
        return True

    try:
        outcome = await batch.read_batch(read, claim, take)
    except Malformed:
        outcome = "protocol_error"
    for item in case["items"]:
        results.setdefault(item["id"], "not_received")
    return outcome, results, saved


def test_batch_header_layout():
    joined = b""
    for _, offset, data in ALL["layout"]:
        assert offset == len(joined)
        joined += bytes.fromhex(data)
    assert joined.hex() == ALL["header_hex"]
    assert ALL["max_batch_item"] == batch.MAX_ITEM_BYTES
    header = run(read_header(reader(joined)))
    assert header == Header(ALL["transfer_id"], ALL["batch_id"], 0, None, mode=2, zstd=False)
    assert header.encode() == joined


@cases(ALL["cases"])
def test_batch_vectors(case):
    outcome, results, saved = run(run_batch_vector(case))
    assert outcome == case["stream_outcome"]
    assert results == case["expected"]
    assert {k: v.hex() for k, v in saved.items()} == case["saved_hex"]


@cases(ALL["bad_headers"])
def test_bad_batch_headers(case):
    with pytest.raises(Malformed):
        run(read_header(reader(bytes.fromhex(case["stream_hex"]))))


def test_exact_256kib_cap_is_accepted_and_256kib_plus_one_is_refused():
    exact = b"a" * batch.MAX_ITEM_BYTES
    item_ok = {"id": "1", "kind": "file", "size": len(exact)}
    assert batch.eligible(item_ok)
    assert not batch.eligible({"id": "2", "kind": "file", "size": batch.MAX_ITEM_BYTES + 1})

    stream = (
        Header(ALL["transfer_id"], "batch-cap", 0, None, mode=2).encode()
        + batch.encode_record("1", exact)
        + batch.SENTINEL
    )
    outcome, results, saved = run(run_batch_vector({"items": [item_ok], "stream_hex": stream.hex()}))
    assert outcome == "ok"
    assert results == {"1": "saved"}
    assert saved["1"] == exact


def test_off_by_default():
    assert capability.X_SMALL_BATCH not in hello.ours()["capabilities"]
    assert capability.X_SMALL_BATCH in hello.ours(small_batch=True)["capabilities"]


@pytest.mark.parametrize("on", [(True, True), (True, False), (False, True)])
def test_live_multi_file_batch_and_fallback(tmp_path, monkeypatch, on):
    """Multi-file transfers use mode 2 only when both peers enable `x-small-batch`; large files
    still travel in mode 0 alongside the batch."""
    files = {
        "a.txt": b"alpha",
        "empty.txt": b"",
        "b.txt": b"bravo" * 100,
        "c.bin": os.urandom(8192),
        "large.bin": os.urandom(batch.MAX_ITEM_BYTES + 1024),
    }
    batches_sent: list[list[str]] = []
    orig = send.Sending._send_batch

    async def spy_batch(self, batch_id, chunk):
        batches_sent.append([item["path"] for item, _ in chunk])
        return await orig(self, batch_id, chunk)

    monkeypatch.setattr(send.Sending, "_send_batch", spy_batch)

    async def go():
        async with Devices(tmp_path) as d:
            for name, data in files.items():
                (tmp_path / "src" / name).write_bytes(data)
            d.a.small_batch, d.b.small_batch = on
            got = await d.push(*files)
            assert got == {name: "saved" for name in files}
        for name, data in files.items():
            assert (tmp_path / "in" / name).read_bytes() == data

    run(go())
    if all(on):
        assert len(batches_sent) == 1
        assert set(batches_sent[0]) == {"a.txt", "empty.txt", "b.txt", "c.bin"}
    else:
        assert batches_sent == []


async def _raw_session(d, caps: list[str]):
    """Connects `d.b` to `d.a` on a single-transfer v2 session with `caps`."""
    conn = await d.b._connect(d.link, frames.ALPN)
    control = Control(await conn.open_bi())
    ours = hello.ours(small_batch=capability.X_SMALL_BATCH in caps)
    ours["capabilities"] = list(caps)
    await control.say(ours)
    theirs = await control.hear(frames.FIRST_MESSAGE)
    assert theirs["type"] == "hello"
    control.greeted(Negotiated(d.a.id, ours, theirs))
    return conn, control


def test_live_batch_hash_mismatch_truncated_duplicate_foreign_oversized_and_unnegotiated(tmp_path):
    """Exercises real wire batches against `receive.py` for every error path in §11.9."""

    async def go():
        async with Devices(tmp_path) as d:
            d.a.small_batch = True

            # 1. Hash mismatch on middle item: items 1 and 3 commit, item 2 fails hash_mismatch.
            conn, control = await _raw_session(d, [capability.X_SMALL_BATCH])
            try:
                items = [
                    {"id": "1", "kind": "file", "path": "m1.txt", "size": 5},
                    {"id": "2", "kind": "file", "path": "m2.txt", "size": 5},
                    {"id": "3", "kind": "file", "path": "m3.txt", "size": 6},
                ]
                await control.say({"type": "offer", "transfer_id": "t-hash", "items": items})
                assert (await control.hear(frames.FIRST_MESSAGE))["type"] == "accept"
                uni = await conn.open_uni()
                payload = (
                    Header("t-hash", "batch-0", 0, None, mode=2).encode()
                    + batch.encode_record("1", b"hello")
                    + batch.encode_record("2", b"wrong", digest=bytes(32))
                    + batch.encode_record("3", b"world!")
                    + batch.SENTINEL
                )
                await uni.write_all(payload)
                await uni.finish()
                comp = await control.hear(frames.FIRST_MESSAGE)
                assert comp["type"] == "complete"
                by_id = {i["id"]: i for i in comp["items"]}
                assert by_id["1"]["status"] == "saved"
                assert by_id["2"] == {"id": "2", "status": "failed", "reason": "hash_mismatch"}
                assert by_id["3"]["status"] == "saved"
                assert (tmp_path / "in" / "m1.txt").read_bytes() == b"hello"
                assert not (tmp_path / "in" / "m2.txt").exists()
                assert (tmp_path / "in" / "m3.txt").read_bytes() == b"world!"
            finally:
                control.drop()
                conn.close(frames.DONE, b"")

            # 2. Truncated mid-batch: item 1 stays saved, item 2 fails not_received.
            conn, control = await _raw_session(d, [capability.X_SMALL_BATCH])
            try:
                items = [
                    {"id": "1", "kind": "file", "path": "tr1.txt", "size": 5},
                    {"id": "2", "kind": "file", "path": "tr2.txt", "size": 5},
                ]
                await control.say({"type": "offer", "transfer_id": "t-trunc", "items": items})
                assert (await control.hear(frames.FIRST_MESSAGE))["type"] == "accept"
                uni = await conn.open_uni()
                payload = (
                    Header("t-trunc", "batch-0", 0, None, mode=2).encode()
                    + batch.encode_record("1", b"hello")
                    + struct.pack(">H", 1)
                    + b"2"
                    + struct.pack(">Q", 5)
                    + b"he"
                )
                await uni.write_all(payload)
                await uni.finish()
                comp = await control.hear(frames.FIRST_MESSAGE)
                by_id = {i["id"]: i for i in comp["items"]}
                assert by_id["1"]["status"] == "saved"
                assert by_id["2"] == {"id": "2", "status": "failed", "reason": "not_received"}
                assert (tmp_path / "in" / "tr1.txt").read_bytes() == b"hello"
                assert not (tmp_path / "in" / "tr2.txt").exists()
            finally:
                control.drop()
                conn.close(frames.DONE, b"")

            # 3. Duplicate and foreign items stop the batch fail-closed while preserving item 1.
            for label, bad_record in (
                ("dup", batch.encode_record("1", b"hello")),
                ("foreign", batch.encode_record("99", b"oops!")),
            ):
                conn, control = await _raw_session(d, [capability.X_SMALL_BATCH])
                try:
                    items = [
                        {"id": "1", "kind": "file", "path": f"{label}1.txt", "size": 5},
                        {"id": "2", "kind": "file", "path": f"{label}2.txt", "size": 5},
                    ]
                    await control.say({"type": "offer", "transfer_id": f"t-{label}", "items": items})
                    assert (await control.hear(frames.FIRST_MESSAGE))["type"] == "accept"
                    uni = await conn.open_uni()
                    payload = (
                        Header(f"t-{label}", "batch-0", 0, None, mode=2).encode()
                        + batch.encode_record("1", b"hello")
                        + bad_record
                        + batch.encode_record("2", b"world")
                        + batch.SENTINEL
                    )
                    try:
                        await uni.write_all(payload)
                        await uni.finish()
                    except Exception:
                        pass
                    # Item 2 was not delivered by the aborted batch; send it cleanly in mode 0 to
                    # prove item 1 stayed saved and item 2 remained unsettled.
                    uni2 = await conn.open_uni()
                    await uni2.write_all(
                        Header(f"t-{label}", "2", 0, 5, mode=0).encode() + b"world" + blake3(b"world").digest()
                    )
                    await uni2.finish()
                    comp = await control.hear(frames.FIRST_MESSAGE)
                    by_id = {i["id"]: i for i in comp["items"]}
                    assert by_id["1"]["status"] == "saved"
                    assert by_id["2"]["status"] == "saved"
                finally:
                    control.drop()
                    conn.close(frames.DONE, b"")

            # 4. Oversized item (> 256 KiB) in a batch stream is rejected immediately fail-closed.
            conn, control = await _raw_session(d, [capability.X_SMALL_BATCH])
            try:
                oversize = batch.MAX_ITEM_BYTES + 1
                items = [{"id": "1", "kind": "file", "path": "big.bin", "size": oversize}]
                await control.say({"type": "offer", "transfer_id": "t-over", "items": items})
                assert (await control.hear(frames.FIRST_MESSAGE))["type"] == "accept"
                uni = await conn.open_uni()
                payload = (
                    Header("t-over", "batch-0", 0, None, mode=2).encode()
                    + struct.pack(">H", 1)
                    + b"1"
                    + struct.pack(">Q", oversize)
                )
                try:
                    await uni.write_all(payload)
                    await uni.finish()
                except Exception:
                    pass
                comp = await control.hear(frames.FIRST_MESSAGE)
                assert comp["items"] == [{"id": "1", "status": "failed", "reason": "not_received"}]
            finally:
                control.drop()
                conn.close(frames.DONE, b"")

            # 5. Trailing byte after 0x0000 sentinel triggers connection protocol error (code 1).
            conn, control = await _raw_session(d, [capability.X_SMALL_BATCH])
            try:
                items = [{"id": "1", "kind": "file", "path": "trail.txt", "size": 5}]
                await control.say({"type": "offer", "transfer_id": "t-trail", "items": items})
                assert (await control.hear(frames.FIRST_MESSAGE))["type"] == "accept"
                uni = await conn.open_uni()
                payload = (
                    Header("t-trail", "batch-0", 0, None, mode=2).encode()
                    + batch.encode_record("1", b"hello")
                    + batch.SENTINEL
                    + b"\x99"
                )
                await uni.write_all(payload)
                await uni.finish()
                async with asyncio.timeout(5):
                    await conn.closed()
                reason = str(conn.close_reason() or "")
                assert "protocol error" in reason or "1" in reason
            finally:
                control.drop()
                conn.close(frames.DONE, b"")

            # 6. Mode 2 when `x-small-batch` is NOT negotiated -> connection protocol error (code 1).
            d.a.small_batch = False
            conn, control = await _raw_session(d, [])
            try:
                items = [{"id": "1", "kind": "file", "path": "unneg.txt", "size": 5}]
                await control.say({"type": "offer", "transfer_id": "t-unneg", "items": items})
                assert (await control.hear(frames.FIRST_MESSAGE))["type"] == "accept"
                uni = await conn.open_uni()
                payload = (
                    Header("t-unneg", "batch-0", 0, None, mode=2).encode()
                    + batch.encode_record("1", b"hello")
                    + batch.SENTINEL
                )
                await uni.write_all(payload)
                await uni.finish()
                async with asyncio.timeout(5):
                    await conn.closed()
                reason = str(conn.close_reason() or "")
                assert "protocol error" in reason or "1" in reason
                assert not (tmp_path / "in" / "unneg.txt").exists()
            finally:
                control.drop()
                conn.close(frames.DONE, b"")

    run(go())


def test_live_batch_100_files_unsavable_commit_and_write_saves_98_without_stall(tmp_path, monkeypatch):
    """Regression (Finding 1 & 2): 100 files in one mode 2 batch where 1 fails commit (`not_saved`)
    and 1 fails mid-write (`storage_full`). Receiver must drain unread bytes and save the other 98
    files cleanly with zero 60 s stall."""
    files = {f"f{i:03d}.bin": bytes([(i * 29) & 0xFF]) * 4096 for i in range(100)}

    async def go():
        async with Devices(tmp_path) as d:
            for name, data in files.items():
                (tmp_path / "src" / name).write_bytes(data)
            d.a.small_batch = d.b.small_batch = True

            orig_move = d.a._move
            orig_writer = d.a._writer

            def faulty_move(source, root, name, intend=lambda target: None):
                if name == "f037.bin":
                    raise OSError(errno.EACCES, "cannot commit")
                return orig_move(source, root, name, intend)

            def faulty_writer(file, inc, item):
                write = orig_writer(file, inc, item)
                if item["path"] == "f060.bin":

                    def fail_enospc(data):
                        raise OSError(errno.ENOSPC, "no space left")

                    return fail_enospc
                return write

            monkeypatch.setattr(d.a, "_move", faulty_move)
            monkeypatch.setattr(d.a, "_writer", faulty_writer)

            started = time.monotonic()
            async with asyncio.timeout(10):
                out = await send.push(d.b, d.link, [tmp_path / "src" / name for name in files])
            assert time.monotonic() - started < 10

            by_path = {item["path"]: item for item in out["items"]}
            assert len(by_path) == 100
            for name, data in files.items():
                if name == "f037.bin":
                    assert by_path[name]["status"] == "failed"
                    assert by_path[name]["reason"] == "not_saved"
                    assert not (tmp_path / "in" / name).exists()
                elif name == "f060.bin":
                    assert by_path[name]["status"] == "failed"
                    assert by_path[name]["reason"] == "storage_full"
                    assert not (tmp_path / "in" / name).exists()
                else:
                    assert by_path[name]["status"] == "saved", by_path[name]
                    assert (tmp_path / "in" / name).read_bytes() == data

    run(go())


@pytest.mark.parametrize("stop_kind", ["cancel", "pause"])
def test_live_batch_100_files_one_stopped_in_flight_saves_99_without_stall(tmp_path, stop_kind):
    """Regression (Finding 1 & 2): 100 files in one mode 2 batch where item 50 is cancelled/paused
    while its record is already in flight. Receiver drains item 50 and saves the other 99 files."""

    async def go():
        async with Devices(tmp_path) as d:
            d.a.small_batch = True
            conn, control = await _raw_session(d, [capability.X_SMALL_BATCH, "pause"])
            try:
                transfer = f"t-100-{stop_kind}"
                items = []
                payload = bytearray(Header(transfer, "batch-0", 0, None, mode=2).encode())
                expected_data: dict[str, bytes] = {}
                for i in range(100):
                    iid = f"{i:04d}"
                    name = f"s{i:03d}.bin"
                    data = bytes([(i * 19) & 0xFF]) * 2048
                    items.append({"id": iid, "kind": "file", "path": name, "size": len(data)})
                    payload += batch.encode_record(iid, data)
                    if i != 50:
                        expected_data[name] = data
                payload += batch.SENTINEL

                await control.say({"type": "offer", "transfer_id": transfer, "items": items})
                assert (await control.hear(frames.FIRST_MESSAGE))["type"] == "accept"
                reason = "user_paused" if stop_kind == "pause" else "user_cancelled"
                await control.say({"type": stop_kind, "transfer_id": transfer, "item_ids": ["0050"], "reason": reason})
                await asyncio.sleep(0.05)

                uni = await conn.open_uni()
                await uni.write_all(bytes(payload))
                await uni.finish()

                async with asyncio.timeout(10):
                    while (comp := await control.hear(frames.FIRST_MESSAGE))["type"] == "progress":
                        pass
                assert comp["type"] == "complete"
                by_id = {i["id"]: i for i in comp["items"]}
                want_stopped = "paused" if stop_kind == "pause" else "cancelled"
                for i in range(100):
                    iid = f"{i:04d}"
                    assert by_id[iid]["status"] == (want_stopped if i == 50 else "saved")
                for name, data in expected_data.items():
                    assert (tmp_path / "in" / name).read_bytes() == data
                assert not (tmp_path / "in" / "s050.bin").exists()
            finally:
                control.drop()
                conn.close(frames.DONE, b"")

    run(go())


def test_live_batch_40_files_cancel_one_mid_stream_saves_39(tmp_path, monkeypatch):
    """Regression (Finding 1 & 2): cancelling 1 of 40 files mid-batch on the Python sender must
    not reset the batch stream or drop earlier/later files."""
    files = {f"m{i:02d}.bin": bytes([(i + 1) & 0xFF]) * 8192 for i in range(40)}

    async def go():
        async with Devices(tmp_path) as d:
            for name, data in files.items():
                (tmp_path / "src" / name).write_bytes(data)
            d.a.small_batch = d.b.small_batch = True

            orig_send_batch = send.Sending._send_batch

            async def cancel_at_15(self, batch_id, chunk):
                loop = asyncio.get_running_loop()
                target_id = next(item["id"] for item, _ in chunk if item["path"] == "m15.bin")
                orig_source = self.sources[target_id]

                def hook_open():
                    loop.call_soon_threadsafe(d.b.cancel_items, [target_id])
                    time.sleep(0.02)
                    return orig_source()

                self.sources[target_id] = hook_open
                return await orig_send_batch(self, batch_id, chunk)

            monkeypatch.setattr(send.Sending, "_send_batch", cancel_at_15)

            async with asyncio.timeout(10):
                out = await send.push(d.b, d.link, [tmp_path / "src" / name for name in files])
            by_path = {item["path"]: item for item in out["items"]}
            assert len(by_path) == 40
            for name, data in files.items():
                if name == "m15.bin":
                    assert by_path[name]["status"] == "cancelled", by_path[name]
                    assert not (tmp_path / "in" / name).exists()
                else:
                    assert by_path[name]["status"] == "saved", by_path[name]
                    assert (tmp_path / "in" / name).read_bytes() == data

    run(go())
