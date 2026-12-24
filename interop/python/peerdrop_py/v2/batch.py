"""`x-small-batch` (§11.9): sequential small whole files on one mode 2 data stream."""

import struct
from collections.abc import Awaitable, Callable

from blake3 import blake3

from ..rules import CHUNK, Malformed, read_exact, valid_id

MAX_ITEM_BYTES = 256 * 1024  # 256 KiB cap per file in a batch stream
MAX_BATCH_BYTES = 4 * 1024 * 1024  # soft sender cap per batch stream
MAX_BATCH_ITEMS = 256  # soft sender cap per batch stream
SENTINEL = b"\x00\x00"


def eligible(item: dict, want: dict | None = None) -> bool:
    """Whether `item` (accepted as `want`) may travel in a mode 2 batch stream (§11.9)."""
    if item.get("kind") != "file":
        return False
    size = item.get("size")
    if size is None or not 0 <= size <= MAX_ITEM_BYTES:
        return False
    if want is not None and (want.get("offset") or "ranges" in want):
        return False
    return True


def encode_record(item_id: str, data: bytes, digest: bytes | None = None) -> bytes:
    """Encodes one item record: `iid_len | item_id | file_len | file_bytes | blake3`."""
    valid_id(item_id)
    if len(data) > MAX_ITEM_BYTES:
        raise ValueError(f"file exceeds max_batch_item ({MAX_ITEM_BYTES} bytes)")
    raw_id = item_id.encode("ascii")
    trailer = blake3(data).digest() if digest is None else digest
    if len(trailer) != 32:
        raise ValueError("blake3 trailer must be 32 bytes")
    return struct.pack(">H", len(raw_id)) + raw_id + struct.pack(">Q", len(data)) + data + trailer


def partition_batches(pairs: list[tuple[dict, dict]]) -> list[list[tuple[dict, dict]]]:
    """Splits eligible `(item, want)` pairs into bounded batch chunks."""
    batches: list[list[tuple[dict, dict]]] = []
    current: list[tuple[dict, dict]] = []
    size_sum = 0
    for item, want in pairs:
        size = item["size"]
        if current and (len(current) >= MAX_BATCH_ITEMS or size_sum + size > MAX_BATCH_BYTES):
            batches.append(current)
            current, size_sum = [], 0
        current.append((item, want))
        size_sum += size
    if current:
        batches.append(current)
    return batches


async def _read_up_to(read: Callable[[int], Awaitable[bytes]], n: int) -> bytes:
    out = bytearray()
    while len(out) < n:
        part = await read(n - len(out))
        if not part:
            break
        out += part
    return bytes(out)


async def drain_bytes(read: Callable[[int], Awaitable[bytes]], count: int) -> bool:
    """Consumes and discards exactly `count` bytes from `read`. Returns `False` on premature EOF."""
    left = count
    while left > 0:
        data = await read(min(left, CHUNK))
        if not data:
            return False
        left -= len(data)
    return True


async def read_record_body(
    read: Callable[[int], Awaitable[bytes]],
    file_len: int,
    write: Callable[[bytes], None],
) -> tuple[bytes, bytes]:
    """Reads `file_len` bytes into `write` while hashing, then reads the 32-byte BLAKE3 trailer.
    Returns `(computed_digest, trailer)`. Raises `EOFError` on truncation."""
    hasher = blake3()
    left = file_len
    while left:
        data = await read(min(left, CHUNK))
        if not data:
            raise EOFError
        write(data)
        hasher.update(data)
        left -= len(data)
    trailer = await read_exact(read, 32)
    return hasher.digest(), trailer


async def read_batch(
    read: Callable[[int], Awaitable[bytes]],
    claim: Callable[[str, int], dict | None],
    take: Callable[[dict, int], Awaitable[bool]],
) -> str:
    """Reads the payload of a mode 2 batch stream after its `PDD2` header (§11.9).

    `claim(item_id, file_len)` validates `item_id` and `file_len` BEFORE any `file_bytes` are
    read; returning `None` aborts the batch stream fail-closed (`"stopped"`).
    `take(item, file_len)` reads `file_len + 32` bytes, verifies and commits the item, returning
    `True` to continue reading subsequent records or `False` to stop the stream (`"stopped"`).

    Returns `"ok"` on clean sentinel + FIN, `"stopped"` on fail-closed abort or truncation, or
    raises `Malformed` on framing violations (connection protocol error, code 1).
    """
    records = 0
    while True:
        raw_iid_len = await _read_up_to(read, 2)
        if len(raw_iid_len) < 2:
            return "stopped"
        (iid_len,) = struct.unpack(">H", raw_iid_len)
        if iid_len == 0:
            if records == 0:
                raise Malformed("empty batch stream")
            if await read(1):
                raise Malformed("trailing bytes after batch sentinel")
            return "ok"
        if iid_len > 64:
            raise Malformed("batch record item_id too long")
        try:
            raw_id = await read_exact(read, iid_len)
        except EOFError:
            return "stopped"
        try:
            item_id = valid_id(raw_id.decode("ascii"))
        except UnicodeDecodeError:
            raise Malformed("non-ASCII batch record item_id") from None
        try:
            (file_len,) = struct.unpack(">Q", await read_exact(read, 8))
        except EOFError:
            return "stopped"
        item = claim(item_id, file_len)
        if item is None:
            return "stopped"
        records += 1
        if not await take(item, file_len):
            return "stopped"
