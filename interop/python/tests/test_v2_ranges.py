"""Ranges of files (§7.4, §7.5) as the product makes, checks and asks for them."""

import asyncio
import io
import time

import pytest
from blake3 import blake3
from peerdrop_py import rules
from peerdrop_py.v2 import bao, fetch, receive, send
from test_fixtures import cases
from test_peer import Pair, refuse_a_sync, run
from test_v2_code import without_a_token
from test_v2_contract import BAO, payload_of

GROUP = 16_384


def test_partial_file_writes_finish_or_fail_on_a_stall():
    class Short(io.BytesIO):
        interrupted = False

        def write(self, data):
            if self.tell() == 2 and not self.interrupted:
                self.interrupted = True
                raise InterruptedError
            return super().write(data[:2]) if self.tell() < 6 else 0

    file = Short()
    rules.write_all(file, b"abcdef")
    assert file.interrupted and file.getvalue() == b"abcdef"
    with pytest.raises(OSError, match="no progress"):
        rules.write_all(file, b"x")

    class Invalid:
        def write(self, data):
            return len(data) + 1

    with pytest.raises(OSError, match="too many"):
        rules.write_all(Invalid(), b"x")


def parts_of(case) -> list[bytes]:
    """What this peer sends for a range, in hex, as the vectors have the pairs."""
    data = blake3(b"").digest(length=case["size"])
    root, outboard = bao.outboard(io.BytesIO(data).read, case["size"])
    assert (root.hex(), len(outboard)) == (case["root"], case["outboard_len"])
    walk, out = bao.Walk(root, case["size"], case["range"]), []
    while part := walk.next():
        kind, at, length = part
        out.append((outboard if kind == "pair" else data)[at : at + length])
        assert walk.take(out[-1])
    return out


def takes(payload: bytes, size, root: str, range_) -> bool:
    """What this peer makes of a stream."""
    walk, at = bao.Walk(bytes.fromhex(root), size, range_), 0
    while part := walk.next():
        data = payload[at : at + part[2]]
        if len(data) < part[2] or not walk.take(data):
            return False
        at += part[2]
    return at == len(payload)


@cases(BAO["valid"])
def test_a_range(case):
    payload = b"".join(parts_of(case))
    assert blake3(payload).hexdigest() == case["payload_blake3"]
    assert takes(payload, case["size"], case["root"], case["range"])
    place = case["offset"], case["body_len"]
    assert bao.span(case["range"], case["size"]) == place
    assert bao.range_of(*place, case["size"]) == tuple(case["range"])


def test_a_group_with_the_right_hash_but_wrong_length_is_rejected():
    walk = bao.Walk(blake3(b"short").digest(), 6, (0, 1))
    assert not walk.take(b"short")
    assert walk.next() == ("group", 0, 6)


def test_one_write_carries_a_group_and_its_proof():
    data = blake3(b"binary").digest(length=3 * GROUP + 7)
    root, outboard = bao.outboard(io.BytesIO(data).read, len(data))
    walk = bao.Walk(root, len(data), (1, 4))
    pieces = []
    with io.BytesIO(data) as source:
        while walk.next():
            pieces.append(send.checked_group(walk, outboard, source))
    assert len(pieces) == 3
    assert takes(b"".join(pieces), len(data), root.hex(), (1, 4))


def test_digest_reads_are_bounded_and_detect_a_changed_source():
    data = b"x" * (rules.CHUNK + 5)

    class Source(io.BytesIO):
        def read(self, size=-1):
            assert 0 < size <= rules.CHUNK
            return super().read(size)

    item = {"kind": "file", "id": "i", "size": len(data)}
    send.add_digests([item], {"i": lambda: Source(data)})
    assert item["blake3"] == blake3(data).hexdigest()
    for changed in (data[:-1], data + b"x"):
        with pytest.raises(OSError):
            send.add_digests([item], {"i": lambda changed=changed: Source(changed)})


def good_of(case):
    return next(c for c in BAO["valid"] if (c["size"], c["range"]) == (case["size"], case["range"]))


@cases(BAO["claims"])
def test_a_wrong_size(case):
    good = good_of(case)
    got = takes(payload_of(good), case["claimed"], good["root"], case["range"])
    assert got == case["verifies"]


@cases(BAO["invalid"])
def test_a_bad_range(case):
    payload, change = bytearray(payload_of(good_of(case))), case["change"] or {}
    if "flip" in change:
        payload[change["flip"]] ^= 1
    if "cut" in change:
        del payload[-change["cut"] :]
    payload += bytes.fromhex(change.get("add_hex", ""))
    assert not takes(bytes(payload), case["size"], case["root"], case["range"])


@pytest.mark.parametrize(
    "offset, length",
    [(0, None), (0, 0), (0, GROUP - 1), (0, GROUP + 1), (1, GROUP), (2 * GROUP, 5), (GROUP, 101), (2**53, GROUP)],
)
def test_a_stream_that_is_no_range(offset, length):
    assert bao.range_of(offset, length, GROUP + 100) is None


def test_what_is_missing():
    size = 5 * GROUP + 100
    data = bytearray(blake3(b"").digest(length=size))
    root, outboard = bao.outboard(io.BytesIO(data).read, size)

    def missing(data, outboard):
        from_ = {"pair": outboard, "group": data}
        return bao.missing(lambda kind, at, n: bytes(from_[kind][at : at + n]), root, size)

    assert missing(data, outboard) == []
    data[2 * GROUP + 7] ^= 1
    assert missing(data, outboard) == [(2, 3)]
    assert missing(data[: 4 * GROUP], outboard) == [(2, 3), (4, 6)]
    assert missing(data, bytes(len(outboard))) == [(0, 6)]


def test_ranges_that_end_together_save_one_file(tmp_path, monkeypatch):
    monkeypatch.setattr(fetch, "PIECE", 2)
    stop, sync = receive.stop, fetch.Fetch.sync

    async def late(stream):
        await stop(stream)
        await asyncio.sleep(0.1)  # the others end meanwhile

    def slow(self):
        sync(self)
        time.sleep(0.3)

    monkeypatch.setattr(receive, "stop", late)
    monkeypatch.setattr(fetch.Fetch, "sync", slow)
    file = tmp_path / "file.bin"
    file.write_bytes(blake3(b"").digest(length=7 * GROUP))

    async def go():
        async with Pair(tmp_path) as pair:
            inbox = pair.a.inbox = tmp_path / "inbox"
            pair.a.ask = lambda offer: asyncio.sleep(0, True)
            addrs = without_a_token(pair.a).addrs
            link = rules.Link(pair.a.id, "push", [], addrs, None)
            out = await send.push(pair.b, link, [file], digests=True)
            assert [i["status"] for i in out["items"]] == ["saved"]
            assert [p.name for p in inbox.iterdir()] == ["file.bin"]

    run(go())


def test_only_what_is_missing_or_damaged_comes_again(tmp_path, monkeypatch):
    size, sent, taken, broken = 7 * GROUP + 100, [], [], [(2, 4)]
    real, real_take = send.Sending._send_range, fetch.Fetch.take

    async def take(self, range_, read, wrote):
        out = await real_take(self, range_, read, wrote)
        taken.append(range_)
        return out

    async def send_range(self, item, range_):
        sent.append(range_)
        if range_ in broken:
            # It breaks inside its first group, each time. The second time ends
            # the file, so the others have to be there first.
            while sent.count(range_) == 2 and len(taken) < 4:
                await asyncio.sleep(0.01)
            item = item | {"blake3": "00" * 32}
        await real(self, item, range_)

    monkeypatch.setattr(send.Sending, "_send_range", send_range)
    monkeypatch.setattr(fetch.Fetch, "take", take)
    monkeypatch.setattr(fetch, "PIECE", 2)
    file = tmp_path / "file.bin"
    file.write_bytes(blake3(b"").digest(length=size))

    async def go():
        async with Pair(tmp_path) as pair:
            inbox = pair.a.inbox = tmp_path / "inbox"
            pair.a.ask = lambda offer: asyncio.sleep(0, True)
            addrs = without_a_token(pair.a).addrs
            link = rules.Link(pair.a.id, "push", [], addrs, None)

            async def push():
                sent.clear()
                out = await send.push(pair.b, link, [file], delivery="d", digests=True)
                return [(i["status"], i.get("reason")) for i in out["items"]]

            assert await push() == [("failed", "not_received")]
            assert sorted(sent) == [(0, 2), (2, 4), (2, 4), (4, 6), (6, 8)]
            partial = next(p for p in (inbox / rules.PARTIALS).iterdir() if "-tree" not in p.name)
            with open(partial, "r+b") as f:
                f.seek(5 * GROUP + 9)
                byte = f.read(1)[0]
                f.seek(-1, 1)
                f.write(bytes([byte ^ 1]))
            broken.clear()
            assert await push() == [("saved", None)]
            assert sorted(sent) == [(2, 4), (5, 6)]
            assert [p.name for p in inbox.iterdir()] == ["file.bin"]
            assert (inbox / "file.bin").read_bytes() == file.read_bytes()

    run(go())


@pytest.mark.parametrize("ranged, paused", [(True, False), (True, True), (False, True)])
def test_what_the_disk_refused_to_save_comes_again(tmp_path, monkeypatch, ranged, paused):
    """The disk may say yes the second time, and the bytes are gone all the same."""
    size, sent, real = 7 * GROUP + 100, [], send.Sending._send_range

    async def send_range(self, item, range_):
        sent.append(range_)
        await real(self, item, range_)

    monkeypatch.setattr(send.Sending, "_send_range", send_range)
    monkeypatch.setattr(fetch, "PIECE", 2)
    file = tmp_path / "file.bin"
    file.write_bytes(blake3(b"").digest(length=size))

    async def go():
        async with Pair(tmp_path) as pair:
            inbox = pair.a.inbox = tmp_path / "inbox"
            pair.a.ask = lambda offer: asyncio.sleep(0, True)
            link = rules.Link(pair.a.id, "push", [], without_a_token(pair.a).addrs, None)

            async def push():
                sent.clear()
                out = await send.push(pair.b, link, [file], delivery="d", digests=ranged)
                return [(i["status"], i.get("reason")) for i in out["items"]]

            refused = refuse_a_sync(monkeypatch, inbox, pair.a.pause if paused else None)
            assert await push() == [("paused", None) if paused else ("failed", "not_saved")]
            # Windows removes no open file, so there an empty one stays.
            assert refused and not any(p.stat().st_size for p in inbox.rglob("*.part"))
            assert await push() == [("saved", None)]
            assert sorted(sent) == ([(0, 2), (2, 4), (4, 6), (6, 8)] if ranged else [])
            assert pair.events[-1]["resumed"] == ({"1": 0} if ranged else {})
            assert (inbox / "file.bin").read_bytes() == file.read_bytes()

    run(go())


def test_a_range_that_cannot_be_written_keeps_the_others(tmp_path, monkeypatch):
    size, sent, taken = 7 * GROUP + 100, [], []
    real, real_take = send.Sending._send_range, fetch.Fetch.take

    async def send_range(self, item, range_):
        sent.append(range_)
        await real(self, item, range_)

    async def take(self, range_, read, wrote):
        if range_ == (2, 4) and len(taken) < 4:
            while len(taken) < 3:
                await asyncio.sleep(0.01)
            taken.append(range_)
            raise OSError("bad disk")
        out = await real_take(self, range_, read, wrote)
        taken.append(range_)
        return out

    monkeypatch.setattr(send.Sending, "_send_range", send_range)
    monkeypatch.setattr(fetch.Fetch, "take", take)
    monkeypatch.setattr(fetch, "PIECE", 2)
    file = tmp_path / "file.bin"
    file.write_bytes(blake3(b"").digest(length=size))

    async def go():
        async with Pair(tmp_path) as pair:
            pair.a.inbox = tmp_path / "inbox"
            pair.a.ask = lambda offer: asyncio.sleep(0, True)
            link = rules.Link(pair.a.id, "push", [], without_a_token(pair.a).addrs, None)
            for status in ("failed", "saved"):
                sent.clear()
                out = await send.push(pair.b, link, [file], delivery="d", digests=True)
                assert [i["status"] for i in out["items"]] == [status]
            assert sent == [(2, 4)]

    run(go())


def test_ranges_that_end_together_save_the_file_once(tmp_path, monkeypatch):
    """Windows gives no new name to a file that the other range still has open."""
    size, taken, syncs = 5 * GROUP, [], []
    real_take, real_sync = fetch.Fetch.take, fetch.Fetch.sync

    async def take(self, *args):
        out = await real_take(self, *args)
        taken.append(args[0])
        while 1 < len(taken) < 3:  # after the first, (0, 2) and (2, 4) come together
            await asyncio.sleep(0.01)
        return out

    def sync(self):
        syncs.append(len(syncs))
        with open(self.partial, "rb"):
            time.sleep(0.2 * len(syncs))  # the second one is still at it when the first is done
        real_sync(self)

    monkeypatch.setattr(fetch.Fetch, "take", take)
    monkeypatch.setattr(fetch.Fetch, "sync", sync)
    monkeypatch.setattr(fetch, "PIECE", 2)
    file = tmp_path / "file.bin"
    file.write_bytes(blake3(b"").digest(length=size))

    async def go():
        async with Pair(tmp_path) as pair:
            inbox = pair.a.inbox = tmp_path / "inbox"
            pair.a.ask = lambda offer: asyncio.sleep(0, True)
            link = rules.Link(pair.a.id, "push", [], without_a_token(pair.a).addrs, None)
            out = await send.push(pair.b, link, [file], digests=True)
            assert [(i["status"], i.get("reason")) for i in out["items"]] == [("saved", None)]
            assert (inbox / "file.bin").read_bytes() == file.read_bytes()
            assert len(taken) == 3 and len(syncs) == 1

    run(go())


@pytest.mark.parametrize("error, status", [(EOFError, "saved"), (OSError, "failed")])
def test_a_range_that_breaks_as_another_ends_is_still_missing(tmp_path, monkeypatch, error, status):
    size, cut, ended, whole = 5 * GROUP, asyncio.Event(), asyncio.Event(), []
    real_take, real_sync = fetch.Fetch.take, fetch.Fetch.sync

    async def take(self, range_, read, wrote):
        async def breaks(n):
            if n < GROUP:
                return await read(n)
            cut.set()
            await ended.wait()
            raise error

        if range_ == (2, 4) and not cut.is_set():
            return await real_take(self, range_, breaks, wrote)
        if range_ == (0, 2):
            await cut.wait()
        out = await real_take(self, range_, read, wrote)
        if range_ == (0, 2):
            ended.set()
        return out

    def sync(self):
        real_sync(self)
        whole.append(self.partial.read_bytes() == file.read_bytes())

    monkeypatch.setattr(fetch.Fetch, "take", take)
    monkeypatch.setattr(fetch.Fetch, "sync", sync)
    monkeypatch.setattr(fetch, "PIECE", 2)
    file = tmp_path / "file.bin"
    file.write_bytes(blake3(b"").digest(length=size))

    async def go():
        async with Pair(tmp_path) as pair:
            inbox = pair.a.inbox = tmp_path / "inbox"
            pair.a.ask = lambda offer: asyncio.sleep(0, True)
            link = rules.Link(pair.a.id, "push", [], without_a_token(pair.a).addrs, None)
            out = await send.push(pair.b, link, [file], digests=True)
            assert [i["status"] for i in out["items"]] == [status]
            assert whole == ([True] if status == "saved" else [])
            # What was checked stays after a failed write.
            assert len([*inbox.rglob("*.part")]) == (0 if status == "saved" else 2)

    run(go())


def test_many_isolated_groups_still_add_up_to_a_whole_file():
    """Coverage keeps every span it was given, past twice the open ranges (L1)."""
    from types import SimpleNamespace

    groups = 4 * bao.MAX_RANGES + 2
    item = {"id": "1", "size": groups * GROUP}
    sending = SimpleNamespace(coverage={}, whole={})
    for g in [*range(0, groups, 2), *range(1, groups, 2)]:
        assert not sending.whole.get("1")
        send.Sending._sent_groups(sending, item, (g, g + 1))  # ty: ignore[invalid-argument-type]
    assert sending.whole["1"]
