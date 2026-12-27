"""What every control message shares (§3). Nothing here touches the network."""

import json
import re
import struct
from collections import Counter
from typing import NamedTuple

from ..rules import Malformed, _str

PROTOCOL = 2
ALPN = b"/peerdrop/2"
# Four streams for each of four transfers started from either side.
INCOMING_STREAMS = 32

# Close codes (§3.5)
DONE, PROTOCOL_ERROR = 0, 1

# Deadlines in seconds (§3.4)
FIRST_MESSAGE = 30
ANSWER = 600  # for this side's person
WAIT = ANSWER + 60  # for the other side's person: longer, so that `no_answer` still arrives
DATA = 60
HASHING = 300  # for the other side to hash bytes that are there already
NO_CHANGE = 600
LAST_WORD = 15


class FrameLimits(NamedTuple):
    """The largest frames that are legal now (§3.1)."""

    lists: int  # offer, accept, complete and delivery_status
    control: int  # everything else


GREETING = FrameLimits(4096, 4096)  # until both hellos are over
LIST_TYPES = {"offer", "accept", "complete", "delivery_status", "x-preview_data"}


class _Object(dict):
    """A JSON object that knows which names came twice."""

    def __init__(self, pairs):
        super().__init__(pairs)
        self.twice = ()
        if len(pairs) != len(self):
            counts = Counter(name for name, _ in pairs)
            self.twice = {name for name, count in counts.items() if count > 1}


def _digits(text):
    return float(text) if text.startswith("-") else int(text)  # `-0` is not digits only


def parse(payload: bytes) -> dict:
    try:
        # int rejects all three non-JSON constants, even in an ignored field.
        raw = json.loads(payload.decode(), object_pairs_hook=_Object, parse_int=_digits, parse_constant=int)
        json.dumps(raw, ensure_ascii=False).encode()  # fails on half a surrogate pair
    except (ValueError, RecursionError):
        raise Malformed("not JSON") from None
    if not isinstance(raw, _Object):
        raise Malformed("not an object")
    return raw


def fields(spec: dict):
    """Checks an object, and keeps only the fields of `spec`. `?`: optional; null is absent."""
    checks = [(name.rstrip("?"), name.endswith("?"), check) for name, check in spec.items()]

    def check_object(v):
        if not isinstance(v, _Object):
            raise Malformed("not an object")
        out = {}
        for name, optional, check in checks:
            if name in v.twice:
                raise Malformed(f"{name} came twice")
            if v.get(name) is not None:
                out[name] = check(v[name])
            elif not optional:
                raise Malformed(f"no {name}")
        return out

    return check_object


def listed(check, least=1, most=None):
    def check_list(v):
        if not isinstance(v, list) or len(v) < least or most is not None and len(v) > most:
            raise Malformed("bad list")
        return [check(i) for i in v]

    return check_list


def code(known, fallback):
    """An unknown code of the right form reads as the fallback (§3.2, rule 8)."""

    def check(v):
        if not re.fullmatch(r"[a-z0-9_-]{1,64}", _str(v)):
            raise Malformed("not a code")
        return v if v in known else fallback

    return check


def short(most):
    def check(v):
        if len(_str(v)) > most:
            raise Malformed("text too long")
        return v

    return check


def encode(message: dict, limits: FrameLimits) -> bytes:
    payload = json.dumps(message, ensure_ascii=False, separators=(",", ":")).encode()
    if len(payload) > (limits.lists if message["type"] in LIST_TYPES else limits.control):
        raise ValueError("the list of files is too long for one transfer: send fewer at once")
    return struct.pack(">I", len(payload)) + payload


async def _up_to(read, n: int) -> bytes:
    out = bytearray()
    while len(out) < n and (part := await read(min(n - len(out), 16 * 1024))):
        out += part
    return bytes(out)


async def read_frame(read, largest) -> bytes:
    """One payload. `largest()` is asked once the length is there, before anything is read.

    EOFError: the stream ended between two frames.
    """
    head = await _up_to(read, 4)
    if not head:
        raise EOFError
    if len(head) < 4:
        raise Malformed("the stream ended inside a frame")
    (length,) = struct.unpack(">I", head)
    if length > largest():
        raise Malformed("frame too long")
    payload = await _up_to(read, length)
    if len(payload) < length:
        raise Malformed("the stream ended inside a frame")
    return payload
