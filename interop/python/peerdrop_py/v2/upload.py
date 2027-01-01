"""One negotiated §11.11 upload. Only the room owns the record and the file name."""

import asyncio
import os
import secrets
import threading
import time
from contextlib import contextmanager, suppress
from blake3 import blake3

from ..rules import Declined, ItemFailed, read_file_body
from . import hold, seal
from .code import release
from .holding import now_ms
from .room import _key, _seen, _uncertain

WINDOW = 8 * 1024 * 1024


@contextmanager
def stage(room, me, sender, request, offer, free, clock=now_ms):
    now, space = clock(), free()
    claimed = []
    try:
        with room.lock:
            p = _stage(room, me, sender, request, offer, space, now, claimed)
            file = room.path(p).open("r+b", buffering=0)
            try:
                file.truncate(p["offset"])
            except BaseException:
                file.close()  # Windows does not remove a file that is open
                raise
            room._writing.add(p["file"])
        room._idle.setdefault(p["file"], (time.monotonic(), _seen(p)))
        try:
            with file:
                yield Upload(room, p, file, clock)
        finally:
            room._writing.discard(p["file"])
    finally:
        for fd in claimed:
            release(fd)


def _stage(room, me, sender, request, offer, space, now, claimed) -> dict:
    """The placement, once its private file is there. Its lock between processes goes to `claimed`."""
    totals, placed = room._load(now)
    key = (sender, offer["x-peerdrop-hold"])
    p = next((q for q in placed if _key(q) == key), None)
    if not p or not request or _key(request) != key or "deleting" in p or "evidence" in p:
        raise Declined("unauthorized")
    r = p["request"]
    if (
        any(request.get(k) != v for k, v in r.items())
        or offer["delivery_id"] != r["upload_id"]
        or offer["items"][0]["size"] != r["sealed_bytes"]
    ):
        raise Declined("unauthorized")
    try:
        permission = hold.read_permission(r["permission"], r["recipient"])
        seal.original(p["sealed_bytes"])
    except hold.Invalid:
        raise Declined("unauthorized") from None
    if _uncertain(p, permission, now) or p.get("file") in room._writing:
        raise Declined("busy")
    if not room._permission(request, me, now) or not seal.usable(permission.seal_key):
        raise Declined("unauthorized")
    if space is None or space < sum(q["sealed_bytes"] - q.get("offset", 0) for q in placed if "deleting" not in q):
        if "file" in p and room._writes(p):
            raise Declined("busy")
        raise Declined("storage_full")
    if new := "file" not in p:
        p.update(file=secrets.token_hex(16), offset=0, highest=0, idle=0, received=0)
    try:
        fd = room._claim(p)
    except OSError:  # a drive without locks keeps no upload
        if new:  # nobody else knows this name, so the lock of another one stays
            with suppress(OSError):
                room.path(p).with_suffix(".lock").unlink()
        raise Declined("storage_full") from None
    if fd is None:
        raise Declined("busy")
    claimed.append(fd)
    if new:
        fd = os.open(room.path(p), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        os.close(fd)
        room._store(totals, placed)
    return p


class Upload:
    def __init__(self, room, p, file, clock):
        self.room, self.key, self.clock = room, _key(p), clock
        self.name, self.file, self.offset = p["file"], file, p["offset"]
        self.path = room.path(p)
        self.size = p["sealed_bytes"]
        self.credit = 0
        self.dirty = self.refused = False
        self._syncing = threading.Lock()  # a cancelled sync goes on in its thread

    def _update(self, more=False, digest=None):
        now = self.clock()
        with self.room.lock:
            self._record(now, more, digest)

    def _record(self, now, more, digest):
        totals, placed = self.room._load(now)
        p = next((p for p in placed if p.get("file") == self.name), None)
        if not p or "evidence" in p or self.name not in self.room._writing:
            raise ItemFailed("not_saved")
        p["received"] -= self.credit
        if digest is not None and self.offset != self.size:
            raise ItemFailed("not_received")
        credit = min(WINDOW, self.size - self.offset, 3 * self.size - p["received"]) if more else 0
        p["received"] += credit
        p["synced_bytes"] = p.get("synced_bytes", 0) + max(0, self.offset - p["offset"])
        p["offset"] = self.offset
        if self.offset > p["highest"]:
            p["highest"] = self.offset
            p["idle"] = 0
        if self.dirty:
            self.room._idle[self.name] = time.monotonic(), _seen(p)
        p.pop("digest", None)
        if digest is not None:
            p["digest"] = digest
        self.room._store(totals, placed)
        self.credit = credit
        self.dirty = False
        self.checkpoint_at = time.monotonic()

    def _look(self):
        """Raises once another process ended the upload, so that one without new bytes lets go of its file too."""
        _, placed = self.room._load(self.clock())
        if self.name not in self.room._writing or not any(p.get("file") == self.name for p in placed):
            raise ItemFailed("not_saved")
        self.checkpoint_at = time.monotonic()

    async def header(self, inbox):
        while True:
            try:
                async with asyncio.timeout(1):
                    return await inbox.next()
            except TimeoutError:
                self._look()

    def _sync(self):
        with self._syncing:
            if self.refused:  # a second try may say yes, with those bytes gone
                raise OSError("not saved")
            try:
                os.fsync(self.file.fileno())
            except OSError:
                self.refused = True
                raise

    async def checkpoint(self, more=False, digest=None):
        if self.dirty or digest is not None:
            await asyncio.to_thread(self._sync)
        self._update(more, digest)

    async def _pace(self, n):
        room = self.room
        now = time.monotonic()
        when = now
        for key in (None, self.key):
            if rate := room.rates.get(key):
                start = max(now - 0.1, room._turns.get(key, now))
                room._turns[key] = start + n / rate
                when = max(when, start)
        if when > now:
            await asyncio.sleep(when - now)

    async def receive(self, header, stream, item, prefix):
        if (
            header.mode
            or header.zstd
            or header.item != "0"
            or header.offset not in (0, self.offset)
            or header.body_len != self.size - header.offset
        ):
            raise ItemFailed("not_received")
        if not header.offset:
            self.offset = 0
            self._update()
            self.file.truncate()
        self.file.seek(self.offset)
        hasher = prefix if self.offset else blake3()
        self._update(more=True)

        async def read(n):
            payload = self.offset < self.size
            remaining = self.checkpoint_at + 1 - time.monotonic()
            if (self.dirty and remaining <= 0) or (payload and not self.credit):
                await self.checkpoint(more=payload)
            if payload:
                if not self.credit:
                    raise ItemFailed("not_received")
                rate = min(self.room.rates.get(k, 4 * n) for k in (None, self.key))
                n = min(n, self.credit, rate // 4)
            receiving = asyncio.create_task(stream.read(n))
            try:
                while not (await asyncio.wait({receiving}, timeout=max(0, remaining)))[0]:
                    if self.dirty:
                        await self.checkpoint(more=payload)
                    else:
                        self._look()
                    remaining = 1
                data = await receiving
            finally:
                receiving.cancel()
            if payload:
                await self._pace(len(data))
            return data

        def write(data):
            if self.name not in self.room._writing or self.file.write(data) != len(data):
                raise ItemFailed("not_saved")
            self.offset += len(data)
            self.credit -= len(data)
            self.dirty = True

        try:
            await read_file_body(read, header.body_len, item, header.offset, hasher, write)
            await self.checkpoint(digest=hasher.hexdigest())
        except BaseException:
            if self.name in self.room._writing and not self.refused and (self.dirty or self.credit):
                saving = asyncio.create_task(self.checkpoint())
                while not saving.done():  # a `pause` often comes right behind the end of the stream
                    with suppress(asyncio.CancelledError):
                        await asyncio.wait({saving})
                saving.result()
            raise


class SealedReader:
    """The standard §7.2 reader rehashes a prefix. Python recomputes its segments on demand."""

    def __init__(self, segments):
        self.segments = segments
        self._reading = threading.Lock()  # a cancelled read goes on in its thread, and `close` waits for it
        self.seek(0)

    def seek(self, offset):
        if offset:
            raise OSError("only restart at zero")
        self.iterator = self.segments()
        self.remaining = b""

    def read(self, n):
        with self._reading:
            if not self.remaining:
                try:
                    self.remaining = next(self.iterator, b"")
                except (ValueError, OSError) as e:
                    raise OSError("sealed source changed") from e
            data, self.remaining = self.remaining[:n], self.remaining[n:]
            return data

    def close(self):
        with self._reading:
            self.iterator.close()
