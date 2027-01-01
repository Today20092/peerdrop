"""One file that comes in ranges (§7.4): what is asked for, and what is checked and written."""

import asyncio
import os

from iroh import iroh_ffi as iroh

from ..rules import ItemFailed, may_run, read_exact, write_all
from . import bao

PIECE = 64  # the most groups of one range: 1 MiB


def outboard_of(partial):
    """Where the outboard is. Its name starts as that of the file, so both are pruned together."""
    return partial.with_name(f"{partial.stem}-tree.part")


class Fetch:
    def __init__(self, item, partial):
        self.item, self.partial = item, partial
        self.outboard_file = outboard_of(partial)
        self.size, self.root = item["size"], bytes.fromhex(item["blake3"])
        self.outboard_len = bao.outboard_len(self.size)
        self.outboard = bytearray(self.outboard_len)
        self.here = 0  # bytes that were there before, and are right
        self.over = self.halted = self.saving = False
        self._want, self._open, self._running = [], [], 0
        self._failed = {}  # how often a range failed, by the group where it did

    @staticmethod
    def can_take(item) -> bool:
        seekable = item["kind"] == "file" and item.get("seekable", True)
        return seekable and "blake3" in item and bao.GROUP < item.get("size", 0) <= bao.MOST

    def look(self, resume):
        """Finds out what an earlier attempt left, and plans the rest. Only what fits the digest
        counts: nothing is remembered of which groups are there."""
        missing = [(0, bao.groups(self.size))]
        if resume and self.partial.exists() and self.outboard_file.exists():
            outboard = self.outboard_file.read_bytes()
            if len(outboard) == self.outboard_len:
                self.outboard[:] = outboard
            with open(self.partial, "rb") as f:

                def read(kind, at, length):
                    if kind == "pair":
                        return bytes(self.outboard[at : at + length])
                    f.seek(at)
                    return f.read(length)

                missing = bao.missing(read, self.root, self.size)
        self.here = self.size - sum(bao.span(r, self.size)[1] for r in missing)
        # All may be here, and an `accept` has to ask for something.
        missing = missing or [(bao.groups(self.size) - 1, bao.groups(self.size))]
        self._want = [(at, min(at + PIECE, end)) for start, end in missing for at in range(start, end, PIECE)]

    def first(self) -> list:
        """For `accept`. The last one, as that shows whether the size is right (§7.5)."""
        self._open = [self._want.pop()]
        return list(self._open)

    def more(self) -> list:
        """What to ask for now."""
        ranges, self._want = sorted(self._want), []
        self._open += ranges
        return ranges

    def arrived(self, header):
        """The open range that a stream brings, if it is one."""
        range_ = bao.range_of(header.offset, header.body_len, self.size)
        if self.over or range_ not in self._open:
            return None
        self._open.remove(range_)
        self._running += 1
        return range_

    def halt(self):
        """Takes no more streams: someone paused or cancelled the file."""
        self._want, self._open, self.halted = [], [], True

    def whole(self) -> bool:
        return not (self.over or self.halted or self.saving or self._want or self._open or self._running)

    async def take(self, range_, read, wrote):
        """Writes what is checked of a range. Returns what `again` needs if it did not all come."""
        walk, upto, reason = bao.Walk(self.root, self.size, range_), range_[0], None
        self.partial.touch()
        try:
            with open(self.partial, "r+b", buffering=0) as f:
                while not self.over and (part := walk.next()):
                    kind, at, length = part
                    data = await read_exact(read, length)
                    if not await asyncio.to_thread(walk.take, data):
                        reason = "hash_mismatch"
                        break
                    if kind == "pair":
                        self.outboard[at : at + length] = data
                        continue
                    f.seek(at)
                    write_all(f, data)
                    upto += 1
                    wrote(length)
            if not reason and not self.over and await read(1):  # it has to end here (§7.5)
                reason = "not_received"
        except (EOFError, iroh.IrohError):
            reason = "not_received"
        finally:
            if not self.over:
                self.outboard_file.write_bytes(self.outboard)
        if not reason:  # one that broke counts until `again` wants its rest, or the file looks whole
            self._running -= 1
        return reason and (range_, upto, reason)

    def again(self, range_, upto, reason):
        """Wants the rest of a range again, unless it failed there twice."""
        # With bytes behind its end, a range did not arrive, though all of it came.
        start = range_[0] if upto == range_[1] else upto
        self._failed[start] = self._failed.get(start, 0) + 1
        if self._failed[start] == 2:
            raise ItemFailed(reason)
        self._want.append((start, range_[1]))
        self._running -= 1

    def sync(self):
        with open(self.partial, "r+b") as f:
            f.truncate(self.size)
            os.fsync(f.fileno())
            may_run(f.fileno(), self.item)
