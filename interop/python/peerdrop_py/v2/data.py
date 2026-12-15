"""The header of a data stream (§7.1). What follows it in mode 0 is as in v1 (§7.2)."""

import struct
from typing import NamedTuple

from ..rules import MAX_INT, UNKNOWN_LENGTH, Malformed, read_exact, valid_id


class Header(NamedTuple):
    transfer: str
    item: str
    offset: int
    body_len: int | None  # None: unknown until the stream ends
    mode: int = 0

    def encode(self) -> bytes:
        ids = b"".join(struct.pack(">H", len(i)) + i.encode() for i in (self.transfer, self.item))
        length = UNKNOWN_LENGTH if self.body_len is None else self.body_len
        return b"PDD2" + bytes([self.mode, 0]) + ids + struct.pack(">QQ", self.offset, length)


async def read_header(read) -> Header:
    """Anything wrong here is a protocol error for the whole connection."""
    try:
        start = await read_exact(read, 6)
        if start[:4] != b"PDD2" or start[4] > 1 or start[5]:
            raise Malformed("not the start of a data stream")
        ids = []
        for _ in range(2):
            (length,) = struct.unpack(">H", await read_exact(read, 2))
            if not 1 <= length <= 64:
                raise Malformed("an id of the wrong length")
            ids.append(valid_id((await read_exact(read, length)).decode("ascii", "replace")))
        offset, length = struct.unpack(">QQ", await read_exact(read, 16))
    except EOFError:
        raise Malformed("a data stream ended inside its header") from None
    mode, unknown = start[4], length == UNKNOWN_LENGTH
    if unknown and (offset or mode) or not unknown and offset + length > MAX_INT:
        raise Malformed("a length that cannot be")
    if mode == 1 and offset % 16_384:
        raise Malformed("a range that starts inside a group")
    return Header(*ids, offset, None if unknown else length, mode)
