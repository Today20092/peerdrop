"""Control messages and data stream headers, with no network (§3, §4.5, §7.1)."""

import json
import re
import struct
from typing import NamedTuple

MAX_INT = 2**53 - 1
UNKNOWN = 2**64 - 1  # body_len of a stream whose length nobody knows
HELLO_BYTES = 4096
LISTS = ("offer", "accept", "complete", "delivery_status")
ID = re.compile(r"[A-Za-z0-9_-]{1,64}")
HEX32 = re.compile(r"[0-9a-f]{64}")
CODE = re.compile(r"[a-z0-9_-]{1,64}")
POLICIES = ("auto", "direct_only", "local_only", "private_only")

BOUNDS = {  # limit: floor, ceiling, required
    "max_control_bytes": (4096, 65536, True),
    "max_list_bytes": (65536, 2097152, True),
    "max_items_per_page": (1, 10000, True),
    "max_total_items": (1, 250000, True),
    "max_concurrent_streams": (1, 64, True),
    "max_concurrent_transfers": (1, 16, False),
    "max_path_bytes": (255, 1024, True),
    "max_file_bytes": (1, MAX_INT, False),
    "max_transfer_bytes": (1, MAX_INT, False),
}
DECLINES = {
    "user_declined", "unauthorized", "token_invalid", "token_expired", "token_used_up",
    "delivery_conflict", "manifest_invalid", "route_policy", "busy", "too_large",
    "storage_full", "unsupported", "internal",
}  # fmt: skip
STATUSES = {"saved", "received", "paused", "skipped", "cancelled", "failed"}
FAILURES = {"not_received", "hash_mismatch", "storage_full", "too_large", "not_saved"}


class Malformed(Exception):
    """The other peer broke a rule. The connection closes with code 1 (§3.3)."""


def need(good, why):
    if not good:
        raise Malformed(why)


# --- JSON (§3.2) ---


class Object(dict):
    """A JSON object that remembers which names it held twice."""

    twice = frozenset()


def _object(pairs):
    out = Object(pairs)
    if len(out) != len(pairs):
        seen = set()
        out.twice = frozenset(k for k, _ in pairs if k in seen or seen.add(k))
    return out


class NotAnInteger:
    """A number that no field of the protocol can hold. Only an unknown field may have one."""


def _int(text):
    return int(text) if len(text) <= 16 and text[0] != "-" else NotAnInteger()


def _constant(text):
    raise ValueError(text)


_ESCAPE = re.compile(r"\\(?:u([0-9a-fA-F]{4})|.)", re.S)


def _lone_surrogate(text):
    half = None  # where a low half must follow
    for found in _ESCAPE.finditer(text):
        code = int(found[1], 16) if found[1] else 0
        if half is not None:
            if found.start() != half or not 0xDC00 <= code < 0xE000:
                return True
            half = None
        elif 0xDC00 <= code < 0xE000:
            return True
        elif 0xD800 <= code < 0xDC00:
            half = found.end()
    return half is not None


_decoder = json.JSONDecoder(
    object_pairs_hook=_object, parse_int=_int, parse_float=lambda text: NotAnInteger(),
    parse_constant=_constant,
)  # fmt: skip


def parse(payload: bytes) -> dict:
    """One well-formed message. Whether it may come now is for the session to say."""
    try:
        text = payload.decode("utf-8")
        if text.startswith("﻿"):
            raise ValueError("a byte order mark")
        message = _decoder.decode(text)
    except (ValueError, RecursionError) as e:
        raise Malformed("not JSON") from e
    need(isinstance(message, dict), "not an object")
    need("\\u" not in text or not _lone_surrogate(text), "half a surrogate pair")
    check = CHECKS.get(message.get("type")) if isinstance(message.get("type"), str) else None
    need(check, "a type that cannot come")
    need("type" not in message.twice, "a field given twice")
    check(message)
    return message


def encode(message: dict) -> bytes:
    payload = json.dumps(message, ensure_ascii=False, separators=(",", ":")).encode()
    return struct.pack(">I", len(payload)) + payload


# --- Fields. Each check takes a value that is there ---


def is_int(v, low=0, high=MAX_INT):
    return type(v) is int and low <= v <= high


def is_id(v):
    return isinstance(v, str) and ID.fullmatch(v) is not None


def is_hex(v):
    return isinstance(v, str) and HEX32.fullmatch(v) is not None


def is_code(v):
    return isinstance(v, str) and CODE.fullmatch(v) is not None


def text_up_to(most, least=0):
    return lambda v: isinstance(v, str) and least <= len(v) <= most


def fields(obj, required: dict, optional: dict):
    need(isinstance(obj, Object), "not an object")
    need(not obj.twice or not any(k in obj.twice for k in (*required, *optional)), "a field given twice")
    for name, good in required.items():
        need(good(obj.get(name)), name)
    for name, good in optional.items():
        need(obj.get(name) is None or good(obj[name]), name)


def many(v, least, most):
    need(isinstance(v, list) and least <= len(v) <= most, "a list of the wrong length")
    return v


def is_list(v):
    return isinstance(v, list)


def limits(v):
    need(isinstance(v, Object), "limits")
    required, optional = {}, {}
    for name, (low, high, must) in BOUNDS.items():
        (required if must else optional)[name] = lambda n, a=low, b=high: is_int(n, a, b)
    fields(v, required, optional)


LABELS = {"app": 256, "app_version": 256, "device_name": 256, "device_kind": 64}


def hello(m):
    fields(
        m,
        {
            "protocol": lambda v: is_int(v, 2, 2), "capabilities": is_list,
            "limits": lambda v: isinstance(v, Object), "route_policy": lambda v: v in POLICIES if isinstance(v, str) else False,
        },
        {"challenge": is_hex, **{k: text_up_to(n) for k, n in LABELS.items()}},
    )  # fmt: skip
    good = text_up_to(64, 1)
    need(all(good(c) for c in many(m["capabilities"], 0, 64)), "capabilities")
    limits(m["limits"])
    need("token" not in m["capabilities"] or m.get("challenge") is not None, "token without a challenge")
    alone = "multi_transfer" not in m["capabilities"]
    need(alone or m["limits"].get("max_concurrent_transfers") is not None, "multi_transfer without its limit")


ITEM = {"id": is_id, "kind": is_code, "path": lambda v: isinstance(v, str)}
ITEM_MORE = {
    "size": is_int, "seekable": lambda v: isinstance(v, bool), "mime": text_up_to(256),
    "modified_ms": is_int, "blake3": is_hex,
}  # fmt: skip


def _no_pages(m, *names):
    need(all(m.get(n) is None for n in names), "pages that nobody agreed on")


def offer(m):
    """`auth` is for the session: its answer is `token_invalid`. Pages are never agreed on here."""
    fields(m, {"transfer_id": is_id, "items": is_list}, {"delivery_id": is_id, "auth": lambda v: isinstance(v, Object)})
    if m.get("auth") is not None:
        fields(m["auth"], {"token_id": lambda v: isinstance(v, str), "mac": lambda v: isinstance(v, str)}, {})
    need(not m.twice & {"manifest", "page_index", "first_item"}, "a field given twice")
    _no_pages(m, "manifest", "page_index", "first_item")
    for item in many(m["items"], 1, 10000):
        fields(item, ITEM, ITEM_MORE)
    need(len({i["id"] for i in m["items"]}) == len(m["items"]), "two items with one id")


def accept(m):
    fields(m, {"transfer_id": is_id, "items": is_list}, {"delivery_id": is_id})
    _no_pages(m, "snapshot_blake3", "page_index", "total_pages")
    for entry in many(m["items"], 1, 10000):
        fields(entry, {"id": is_id}, {"offset": is_int, "prefix_blake3": is_hex})
        need(entry.get("ranges") is None, "ranges that nobody agreed on")
        need(not entry.get("offset") or entry.get("prefix_blake3") is not None, "an offset without its digest")
    need(len({i["id"] for i in m["items"]}) == len(m["items"]), "an item accepted twice")


def complete(m):
    fields(m, {"transfer_id": is_id, "items": is_list}, {"delivery_id": is_id})
    _no_pages(m, "snapshot_blake3", "page_index", "total_pages")
    for entry in many(m["items"], 1, 10000):
        fields(entry, {"id": is_id, "status": is_code}, {"reason": is_code})
        need(entry["status"] not in ("unconfirmed", "unknown"), "a status that is never in complete")
        need(entry["status"] != "failed" or entry.get("reason") is not None, "a failure without a reason")
    need(len({i["id"] for i in m["items"]}) == len(m["items"]), "a result given twice")


def decline(m):
    fields(m, {"reason": is_code}, {"transfer_id": is_id})


def progress(m):
    fields(m, {"transfer_id": is_id}, {"phase": lambda v: v == "waiting_consent", "items": is_list})
    need(m.get("phase") is not None or m.get("items") is not None, "progress of nothing")
    if m.get("items") is not None:
        for entry in many(m["items"], 1, 64):
            fields(entry, {"id": is_id, "phase": is_code, "bytes_done": is_int}, {"bytes_verified": is_int})


def cancel(m):
    fields(m, {"transfer_id": is_id, "reason": is_code}, {})
    need(m.get("item_ids") is None, "a cancel of some items, which nobody agreed on")


# Every other type is of a capability that this peer does not announce, or never comes to it.
CHECKS = {
    "probe": lambda m: None, "hello": hello, "offer": offer, "accept": accept, "decline": decline,
    "complete": complete, "progress": progress, "cancel": cancel,
}  # fmt: skip


def effective(one: dict, other: dict) -> dict:
    """The smaller of each two limits. None is no cap (§4.5)."""
    out = {}
    for name in BOUNDS:
        told = [v for v in (one.get(name), other.get(name)) if v is not None]
        out[name] = min(told) if told else None
    return out


# --- Data streams (§7.1) ---


class Header(NamedTuple):
    transfer: str
    item: str
    offset: int
    length: int | None  # None: unknown until the stream ends
    mode: int = 0

    def encode(self) -> bytes:
        transfer, item = self.transfer.encode(), self.item.encode()
        return b"".join((
            b"PDD2", bytes((self.mode, 0)), struct.pack(">H", len(transfer)), transfer,
            struct.pack(">H", len(item)), item,
            struct.pack(">QQ", self.offset, UNKNOWN if self.length is None else self.length),
        ))  # fmt: skip


async def read_header(exactly) -> Header:
    """`exactly(n)` gives n bytes, or raises EOFError if the stream ends before them."""

    async def name():
        (length,) = struct.unpack(">H", await exactly(2))
        need(1 <= length <= 64, "an id of the wrong length")
        text = (await exactly(length)).decode("latin-1")
        need(is_id(text), "an id of the wrong form")
        return text

    try:
        start = await exactly(6)
        need(start[:4] == b"PDD2" and start[4] in (0, 1) and start[5] == 0, "a bad header")
        transfer, item = await name(), await name()
        offset, length = struct.unpack(">QQ", await exactly(16))
    except EOFError:
        raise Malformed("a stream that ends inside its header") from None
    mode = start[4]
    if length == UNKNOWN:
        need(offset == 0 and mode == 0, "an unknown length that does not start at 0")
        length = None
    else:
        need(offset + length <= MAX_INT, "a stream past 2^53 - 1")
    need(mode == 0 or offset % 16384 == 0, "a range from inside a chunk group")
    return Header(transfer, item, offset, length, mode)
