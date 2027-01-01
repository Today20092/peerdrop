"""The room that transfers take on a drive (§9.2). The free space is made up, so no drive is filled."""

import asyncio
import errno
import io
import os
import subprocess
import time
from pathlib import Path

import pytest
from peerdrop_py import rules
from peerdrop_py.peer import KEPT_PARTIALS, STEP, Peer
from peerdrop_py.v2 import hello, send
from peerdrop_py.v2.send import push
from test_peer import run
from test_v2_code import Meeting
from test_v2_pair import until

LIMIT = 100_000


class Drive(Meeting):
    """A receiver whose drive has `free` bytes left, and a sender with files."""

    async def __aenter__(self):
        await super().__aenter__()
        self.a.short_code = False
        self.inbox, self.free = (self.home / "in"), 10**15
        # Unfinished files take from it. Finished ones do not, so each case finds the same drive.
        self.a.free = lambda _: self.free - sum(f.stat().st_size for f in self.parts())
        return self

    def file(self, name, size) -> Path:
        path = self.home / "src" / name
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(os.urandom(size))
        return path

    def left(self) -> int:
        return self.a._room(self.inbox.resolve())

    def parts(self):
        return list((self.inbox / rules.PARTIALS).glob("*"))

    async def ends(self, *paths, **options):
        """Why it was declined, or how the items ended."""
        out = await push(self.b, self.link, paths, **options)
        ends = [i.get("reason", i["status"]) for i in out["items"]]
        return out.get("declined") or ends


def sparse(file: Path, size: int):
    """A file of `size` bytes with only its last 16 KiB on the disk."""
    file.touch()
    if os.name == "nt":  # before it grows: else NTFS takes all of it
        subprocess.run(["fsutil", "sparse", "setflag", file], check=True, capture_output=True)
    with open(file, "r+b") as f:
        f.seek(size - 16384)
        f.write(bytes(16384))


@pytest.fixture
def stuck(monkeypatch):
    """The names of files of which only the first 60,000 bytes leave."""
    names, body = set(), send.Sending._send_body

    async def some(self, stream, source, hasher, size, *packing):
        if getattr(source, "name", None) and Path(source.name).name in names:
            await stream.write_all(source.read(60_000))
            await asyncio.Event().wait()
        return await body(self, stream, source, hasher, size, *packing)

    monkeypatch.setattr(send.Sending, "_send_body", some)
    return names


@pytest.mark.parametrize("bound, reason", [("free", "storage_full"), ("max_bytes", "too_large")])
def test_what_fits_to_the_byte(tmp_path, monkeypatch, bound, reason):
    monkeypatch.setitem(hello.OURS, "max_items_per_page", 2)  # five files come in pages

    async def go():
        async with Drive(tmp_path) as p:
            setattr(p if bound == "free" else p.a, bound, LIMIT)
            for size in (LIMIT - 1, LIMIT, LIMIT + 1):
                fits = size <= LIMIT
                known = await p.ends(p.file(f"known-{size}", size))
                assert known == (["saved"] if fits else reason)
                pipe = await p.ends(pipe=(f"pipe-{size}", io.BytesIO(os.urandom(size))))
                assert pipe == (["saved"] if fits else [reason])
                many = [p.file(f"{n}-{size}", size - 4 if n == 0 else 1) for n in range(5)]
                assert await p.ends(*many) == (["saved"] * 5 if fits else reason)
                assert not p.parts() and not p.a._room_held

    run(go())


def test_the_hash_pairs_of_a_file_need_room_too(tmp_path):
    async def go():
        async with Drive(tmp_path) as p:
            # 4 groups of 16 KiB have 3 pairs of 64 bytes.
            file, size = p.file("a", 65_536), 65_728
            for free, ends in ((size - 1, "storage_full"), (size, ["saved"])):
                p.free = free
                assert await p.ends(file, digests=True) == ends

    run(go())


def test_empty_files_fit_on_a_full_drive(tmp_path):
    async def go():
        async with Drive(tmp_path) as p:
            p.free = -1  # as when another program took what was promised
            empty = p.file("empty", 0)
            assert await p.ends(empty, pipe=("pipe", io.BytesIO())) == [
                "saved",
                "saved",
            ]
            assert await p.ends(p.file("one", 1)) == "storage_full"

    run(go())


def test_two_transfers_that_fit_only_alone(tmp_path, stuck):
    async def go():
        async with Drive(tmp_path) as p:
            p.free = LIMIT
            stuck.add("first")
            first = asyncio.create_task(p.ends(p.file("first", LIMIT)))
            await until(lambda: p.a._room_held)
            assert await p.ends(p.file("small", 1)) == "storage_full"
            assert await p.ends(pipe=("pipe", io.BytesIO(b"x"))) == ["storage_full"]
            p.b.cancel()
            assert await first == ["cancelled"]
            p.b.cancelled.clear()
            await until(lambda: not p.a._room_held)
            assert await p.ends(p.file("whole", LIMIT)) == ["saved"]

    run(go())


def test_a_buffered_pipe_reaches_the_receiver_before_the_next_write(tmp_path):
    async def go():
        async with Drive(tmp_path) as p:
            read, write = os.pipe()
            with os.fdopen(read, "rb") as source:
                sending = asyncio.create_task(p.ends(pipe=("log", source)))
                with os.fdopen(write, "wb", buffering=0) as writer:
                    for n in (1, 2):
                        writer.write(bytes([n]) * 1024)
                        # Only the possible BLAKE3 trailer is still held back.
                        await until(lambda: any(f.stat().st_size >= n * 1024 - 32 for f in p.parts()))
                assert await sending == ["saved"]
            assert (p.inbox / "log").read_bytes() == bytes([1]) * 1024 + bytes([2]) * 1024

    run(go())


def test_the_room_of_a_file_ends_with_it(tmp_path, stuck):
    async def go():
        async with Drive(tmp_path) as p:
            p.free = 2 * STEP
            stuck.add("first")
            pipe = ("pipe", io.BytesIO(b"x"))
            sending = asyncio.create_task(p.ends(p.file("first", LIMIT), pipe=pipe))
            await until((p.inbox / "pipe").exists)
            await until(lambda: p.left() >= 2 * STEP - LIMIT)
            p.b.cancel()
            await sending
            p.b.cancelled.clear()
            await until(lambda: p.left() == 2 * STEP)

    run(go())


async def paused(p, file, stuck):
    """Leaves 60,000 bytes less a few of `file` at the receiver, and returns where."""
    stuck.add(file.name)
    sending = asyncio.create_task(p.ends(file, delivery="d"))
    await until(lambda: any(f.stat().st_size > 50_000 for f in p.parts()))
    p.b.pause()
    assert await sending == ["paused"]
    stuck.clear()
    (part,) = p.parts()
    return part


def test_a_file_that_starts_again_needs_all_its_room(tmp_path, stuck, monkeypatch):
    async def go():
        async with Drive(tmp_path) as p:
            file = p.file("a", LIMIT)
            part = await paused(p, file, stuck)
            data = bytearray(part.read_bytes())
            data[7] ^= 1
            part.write_bytes(data)
            p.free = LIMIT  # this file fills it
            left, writer = [], Peer._writer

            def watched(*args):
                write = writer(*args)

                def wrote(data):
                    left.append(p.left())
                    write(data)
                    left.append(p.left())

                return wrote

            monkeypatch.setattr(Peer, "_writer", watched)
            assert await p.ends(file, delivery="d") == ["saved"]
            assert left and set(left) == {0}, "nobody else may count on it"

    run(go())


def test_the_holes_of_a_sparse_file_still_need_room(tmp_path, stuck):
    size = 50 * 2**30

    async def go():
        async with Drive(tmp_path) as p:
            file = p.file("huge", 0)
            sparse(file, size)
            part = await paused(p, file, stuck)
            part.unlink()
            sparse(part, size)
            assert part.stat().st_size == size
            # APFS can give out some MiB more than was written.
            p.a.free = lambda _: size - 2**26
            assert await p.ends(file, delivery="d") == "storage_full"

    run(go())


def test_a_crash_leaves_no_part_of_a_pipe(tmp_path):
    root = tmp_path.resolve()
    items = [{"id": "known", "size": 9}, {"id": "old"}, {"id": "new"}]
    parts = [Peer._partial(root, "p", "d", item) for item in items]
    parts[0].parent.mkdir()
    for part in parts:
        part.write_bytes(b"x")
    for part in parts[:2]:
        os.utime(part, (time.time() - 7200, time.time() - 7200))
    Peer._prune_partials(root)
    assert [part.exists() for part in parts] == [True, False, True]


def test_a_clock_set_back_does_not_take_the_newest_part(tmp_path):
    root = tmp_path.resolve()
    parts = [Peer._partial(root, "p", str(n), {"id": "a", "size": 9}) for n in range(KEPT_PARTIALS + 1)]
    parts[0].parent.mkdir()
    for n, part in enumerate(parts):
        part.write_bytes(b"x")
        os.utime(part, (time.time() + 3600 + n, time.time() + 3600 + n))
    # Only one file of the first delivery made progress after the clock changed.
    resumed = Peer._partial(root, "p", "0", {"id": "b", "size": 9})
    resumed.write_bytes(b"x")
    Peer._prune_partials(root)
    assert resumed.exists()
    assert [n for n, part in enumerate(parts) if not part.exists()] == [1], "of the early ones, the oldest goes"


def test_the_room_comes_back_when_the_note_of_a_delivery_fails(tmp_path, monkeypatch):
    def full(*_):
        raise OSError(errno.ENOSPC, "full")

    async def go():
        async with Drive(tmp_path) as p:
            monkeypatch.setattr(Peer, "_remember", full)
            await p.ends(p.file("a", 9))
            assert not p.a._room_held

    run(go())


def test_a_part_that_is_also_a_saved_file_is_let_go(tmp_path):
    """A crash between the two steps of `_move` leaves the part as a second name of the saved
    file. Writing to the part must not change that one."""
    root = tmp_path.resolve()
    part = Peer._partial(root, "p", "d", {"id": "a", "size": 5})
    part.parent.mkdir()
    saved = root / "a.txt"
    saved.write_bytes(b"photo")
    os.link(saved, part)
    Peer._prune_partials(root)
    assert not part.exists() and saved.read_bytes() == b"photo"


def test_a_failed_write_says_that_the_drive_is_full(tmp_path, monkeypatch):
    """The system could not say how much was left."""

    def writer(*_):
        def write(_):
            raise OSError(errno.ENOSPC, "full")

        return write

    async def go():
        async with Drive(tmp_path) as p:
            p.free = 2**64
            monkeypatch.setattr(Peer, "_writer", writer)
            assert await p.ends(p.file("a", 9)) == ["storage_full"]
            assert not p.parts() and not p.a._room_held

    run(go())
