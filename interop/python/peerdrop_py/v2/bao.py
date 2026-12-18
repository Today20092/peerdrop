"""The hash tree over the chunk groups of a file (§7.4, §7.5), from the specification alone.

No Python package gives the chaining values of BLAKE3, so they are computed here, in plain Python.
That makes less than 1 MB/s: enough for tests and repairs, and too slow for large files (`MOST`).
"""

import struct

GROUP = 16_384
PAIR = 64
MAX_RANGES = 1024
# shortcut: larger files go whole (§7.2), for speed; raise it with a compiled BLAKE3 that gives
# chaining values. Outboards are held in memory, which this limits to 16 KiB for each file.
MOST = 4 << 20

IV = (
    0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A, 0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19,
)  # fmt: skip
ORDER = (2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8)
COLUMNS = ((0, 4, 8, 12), (1, 5, 9, 13), (2, 6, 10, 14), (3, 7, 11, 15))
DIAGONALS = ((0, 5, 10, 15), (1, 6, 11, 12), (2, 7, 8, 13), (3, 4, 9, 14))
START, END, PARENT, ROOT = 1, 2, 4, 8
MASK = 0xFFFFFFFF


def _schedule():
    """For each of 56 mixes: the four words of the state, and the two of the message."""
    words = list(range(16))
    for _ in range(7):
        for i, places in enumerate(COLUMNS + DIAGONALS):
            yield *places, words[2 * i], words[2 * i + 1]
        words = [words[i] for i in ORDER]


MIXES = tuple(_schedule())


def compress(cv, block: bytes, counter: int, length: int, flags: int) -> tuple:
    m = struct.unpack("<16I", block.ljust(64, b"\0"))
    s = [*cv, *IV[:4], counter & MASK, counter >> 32, length, flags]
    for ia, ib, ic, id, x, y in MIXES:
        a, b, c, d = s[ia], s[ib], s[ic], s[id]
        a = (a + b + m[x]) & MASK
        d ^= a
        d = (d >> 16 | d << 16) & MASK
        c = (c + d) & MASK
        b ^= c
        b = (b >> 12 | b << 20) & MASK
        a = (a + b + m[y]) & MASK
        d ^= a
        d = (d >> 8 | d << 24) & MASK
        c = (c + d) & MASK
        b ^= c
        s[ia], s[ib], s[ic], s[id] = a, (b >> 7 | b << 25) & MASK, c, d
    return tuple(a ^ b for a, b in zip(s[:8], s[8:]))


def parent(pair: bytes, root: bool) -> bytes:
    return struct.pack("<8I", *compress(IV, pair, 0, 64, PARENT | ROOT * root))


def hash_group(data: bytes, chunk: int, root: bool) -> bytes:
    """The chaining value of up to 16 chunks, of which `chunk` is the first."""
    if len(data) > 1024:
        left = left_of(-(-len(data) // 1024))
        one = hash_group(data[: left * 1024], chunk, False)
        return parent(one + hash_group(data[left * 1024 :], chunk + left, False), root)
    cv, last = IV, max(0, len(data) - 1) // 64
    for i in range(last + 1):
        block = data[64 * i : 64 * i + 64]
        flags = START * (i == 0) | (END | ROOT * root) * (i == last)
        cv = compress(cv, block, chunk, len(block), flags)
    return struct.pack("<8I", *cv)


def left_of(count: int) -> int:
    """How many of `count` parts, 2 or more, are in the left half."""
    return 1 << (count - 1).bit_length() - 1


def groups(size: int) -> int:
    return max(1, -(-size // GROUP))


def outboard_len(size: int) -> int:
    return PAIR * (groups(size) - 1)


def span(range_, size: int) -> tuple[int, int]:
    """Where the bytes of a range start, and how many they are."""
    offset = range_[0] * GROUP
    return offset, min(range_[1] * GROUP, size) - offset


def range_of(offset: int, length: int | None, size: int) -> tuple[int, int] | None:
    """The range whose stream says this."""
    if length is None:
        return None
    range_ = offset // GROUP, max(groups(offset + length), offset // GROUP + 1)
    fits = range_[1] <= groups(size) and span(range_, size) == (offset, length)
    return range_ if fits else None


def outboard(read, size: int) -> tuple[bytes, bytes]:
    """The root and the outboard of a file: every pair, in the order of §7.5. `read(n)` gives its
    next `n` bytes."""
    out = bytearray()

    def node(start, count, root):
        if count == 1:
            want = min(GROUP, size - start * GROUP)
            data = read(want)
            if len(data) != want:
                raise OSError("the file got shorter")
            return hash_group(data, start * 16, root)
        at, left = len(out), left_of(count)
        out.extend(bytes(PAIR))
        pair = node(start, left, False) + node(start + left, count - left, False)
        out[at : at + PAIR] = pair
        return parent(pair, root)

    return node(0, groups(size), True), bytes(out)


class Walk:
    """Goes over the parts of a range in stream order, and checks each against the root."""

    def __init__(self, root: bytes, size: int, range_):
        self.size, self.range = size, range_
        # What is left: first group, number of groups, the place of its pair, its hash.
        self._stack = [(0, groups(size), 0, root)]

    def next(self) -> tuple[str, int, int] | None:
        """What comes next: a "pair" or a "group", its place in the outboard or the file, and its
        length. None once everything was right."""
        if not self._stack:
            return None
        start, count, at, _ = self._stack[-1]
        if count > 1:
            return "pair", at * PAIR, PAIR
        return "group", start * GROUP, min(GROUP, self.size - start * GROUP)

    def take(self, data: bytes) -> bool:
        """Checks the next part, and goes on behind it. Stays where it is if that differs."""
        part = self.next()
        if part is None or len(data) != part[2]:
            return False
        start, count, at, wanted = self._stack[-1]
        root = count == groups(self.size)
        if count == 1:
            good = hash_group(data, start * 16, root) == wanted
        else:
            good = parent(data, root) == wanted
        if not good:
            return False
        self._stack.pop()
        if count > 1:
            left = left_of(count)
            halves = (start + left, count - left, at + left, data[32:]), (start, left, at + 1, data[:32])
            first, end = self.range
            self._stack += [h for h in halves if h[0] < end and first < h[0] + h[1]]
        return True

    def skip(self) -> tuple[int, int]:
        """Goes on behind a part that can't be shown, and all below it. Returns what of the range
        that leaves out."""
        start, count, _, _ = self._stack.pop()
        return max(start, self.range[0]), min(start + count, self.range[1])


def missing(read, root: bytes, size: int) -> list[tuple[int, int]]:
    """What a file does not hold as `root` stands for it. `read(kind, at, length)` reads the file
    or its outboard."""
    walk, out = Walk(root, size, (0, groups(size))), []
    while part := walk.next():
        if walk.take(read(*part)):
            continue
        start, end = walk.skip()
        if out and out[-1][1] == start:
            start = out.pop()[0]
        out.append((start, end))
    return out
