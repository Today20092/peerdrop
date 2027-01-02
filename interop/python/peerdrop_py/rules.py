"""PeerDrop messages and rules. Nothing here touches the network or the disk."""

import base64
import hmac
import ipaddress
import json
import os
import re
import secrets
import struct
import unicodedata
from dataclasses import dataclass, field
from itertools import dropwhile
from urllib.parse import quote, unquote

from blake3 import blake3

PROTOCOL = 1
ALPN = b"/peerdrop/1"
MAX_MESSAGE = 65_536
MAX_LIST_MESSAGE = 2_097_152
LIST_TYPES = {"offer", "accept", "complete", "delivery_status"}
MAX_ITEMS = 10_000
MAX_TEXT = 65_536
MAX_INT = 2**53 - 1
UNKNOWN_LENGTH = 2**64 - 1
CHUNK = 256 * 1024
PARTIALS = ".peerdrop-partial"  # folder inside a destination; no peer may name it


class Malformed(Exception):
    """The peer broke the protocol: close the connection."""


class Lost(Exception):
    """The connection ended before the transfer did."""


class Declined(Exception):
    def __init__(self, reason):
        super().__init__(reason)
        self.reason = reason


# --- Control messages (§3.1, §3.2) ---

KINDS = {"desktop", "phone", "tablet", "web", "cli", "service", "other"}
STATUSES = {"saved", "received", "skipped", "cancelled", "failed"}
ITEM_REASONS = {"not_received", "hash_mismatch", "storage_full", "too_large", "not_saved"}
DECLINES = {
    "user_declined", "unauthorized", "token_invalid", "token_expired", "token_used_up",
    "delivery_conflict", "busy", "too_large", "storage_full", "unsupported", "internal",
}  # fmt: skip


def _str(v):
    if not isinstance(v, str):
        raise Malformed("not a string")
    try:
        v.encode()
    except UnicodeEncodeError:
        raise Malformed("half a surrogate pair") from None
    return v


def _int(v):
    if type(v) is not int or not 0 <= v <= MAX_INT:
        raise Malformed("bad integer")
    return v


def _pattern(regex):
    compiled = re.compile(regex)

    def check(v):
        if not compiled.fullmatch(_str(v)):
            raise Malformed("bad id or digest")
        return v

    return check


valid_id = _pattern(r"[A-Za-z0-9_-]{1,64}")
_hex64 = _pattern(r"[0-9a-f]{64}")


def _one_of(known, fallback):
    return lambda v: v if _str(v) in known else fallback


def _text(v):
    if len(_str(v).encode()) > MAX_TEXT:
        raise Malformed("text over 64 KiB")
    return v


def _strings(v):
    if not isinstance(v, list):
        raise Malformed("not a list")
    return [_str(s) for s in v]


def _object(fields):
    """Checks an object. A name ending in `?` is optional; null counts as absent."""
    spec = [(name.rstrip("?"), name.endswith("?"), check) for name, check in fields.items()]

    def check_object(v):
        if not isinstance(v, dict):
            raise Malformed("not an object")
        out = {}
        for name, optional, check in spec:
            if v.get(name) is not None:
                out[name] = check(v[name])
            elif not optional:
                raise Malformed(f"no {name}")
        return out

    return check_object


def _items(check, may_be_empty=False):
    def check_items(v):
        if not isinstance(v, list) or len(v) > MAX_ITEMS or not (v or may_be_empty):
            raise Malformed("bad items")
        out = [check(i) for i in v]
        if len({i["id"] for i in out}) != len(out):
            raise Malformed("two items with one id")
        return out

    return check_items


_ITEM_KINDS = {
    "file": _object({
        "id": valid_id, "kind": _str, "path": _str, "size?": _int, "mime?": _str,
        "modified_ms?": _int, "blake3?": _hex64,
    }),
    "dir": _object({"id": valid_id, "kind": _str, "path": _str, "modified_ms?": _int}),
    "text": _object({"id": valid_id, "kind": _str, "text": _text, "mime?": _str}),
}  # fmt: skip
_unknown_item = _object({"id": valid_id, "kind": _str})


def _item(v):
    kind = _unknown_item(v)["kind"]
    return _ITEM_KINDS.get(kind, _unknown_item)(v)


def _auth(v):
    """Badly formed is not malformed: it fails later, as `token_invalid`."""
    v = v if isinstance(v, dict) else {}
    out = {k: v.get(k) for k in ("token_id", "mac")}
    return {k: s if isinstance(s, str) and s.isascii() else "" for k, s in out.items()}


_profile = {"app?": _str, "device_name?": _str, "device_kind?": _one_of(KINDS, "other")}
_result = _object({
    "id": valid_id, "status": _one_of(STATUSES, "failed"),
    "reason?": _one_of(ITEM_REASONS, "not_saved"),
})  # fmt: skip
_MESSAGES = {
    "probe": {},
    "profile": {"protocol": _int, "capabilities": _strings, **_profile},
    "refused": {"reason": _str},
    "hello": {"protocol": _int, "capabilities": _strings, "challenge?": _hex64, **_profile},
    "offer": {
        "protocol": _int, "transfer_id": valid_id, "delivery_id?": valid_id,
        "sender?": _object(_profile), "auth?": _auth, "items": _items(_item),
    },
    "accept": {
        "transfer_id": valid_id,
        "items": _items(_object({"id": valid_id, "offset?": _int, "prefix_blake3?": _hex64})),
    },
    "decline": {"transfer_id?": valid_id, "reason": _one_of(DECLINES, "internal")},
    "fetch": {"protocol": _int, "auth?": _auth, "delivery_id?": valid_id},
    "progress": {"transfer_id": valid_id, "bytes_done": _int},
    "cancel": {"transfer_id": valid_id, "reason?": _str},
    "complete": {"transfer_id": valid_id, "items": _items(_result)},
    "delivery_check": {"delivery_id": valid_id},
    "delivery_status": {
        "delivery_id": valid_id, "state": _one_of({"ended", "active", "unknown"}, "unknown"),
        "items?": _items(_result, may_be_empty=True),
    },
}  # fmt: skip
_CHECKS = {name: _object({"type": _str, **fields}) for name, fields in _MESSAGES.items()}


def decode(payload: bytes) -> dict:
    """A checked message: only fields this version knows, with the spec's fallbacks applied."""
    try:
        raw = json.loads(payload.decode())
    except (ValueError, RecursionError):
        raise Malformed("not JSON") from None
    if not isinstance(raw, dict) or not isinstance(raw.get("type"), str):
        raise Malformed("no type")
    check = _CHECKS.get(raw["type"])
    if check is None:
        raise Malformed("unknown type")
    if len(payload) > MAX_MESSAGE and raw["type"] not in LIST_TYPES:
        raise Malformed("message too long")
    return check(raw)


def encode(message: dict) -> bytes:
    payload = json.dumps(message, ensure_ascii=False, separators=(",", ":")).encode()
    limit = MAX_LIST_MESSAGE if message["type"] in LIST_TYPES else MAX_MESSAGE
    if len(payload) > limit:
        raise ValueError("the list of files is too long for one delivery: send fewer at once")
    return struct.pack(">I", len(payload)) + payload


async def read_message(read, largest=MAX_LIST_MESSAGE) -> dict:
    """`read(n)` returns up to n bytes, and b"" at the end of the stream."""
    (length,) = struct.unpack(">I", await read_exact(read, 4))
    if length > largest:
        raise Malformed("frame too long")
    return decode(await read_exact(read, length))


async def read_exact(read, n: int) -> bytes:
    out = bytearray()
    while len(out) < n:
        part = await read(min(n - len(out), 16 * 1024))
        if not part:
            raise EOFError
        out += part
    return bytes(out)


def write_all(file, data):
    """Finish a partial write or report a stalled disk to the caller."""
    view = memoryview(data)
    while view:
        try:
            written = file.write(view)
        except InterruptedError:
            continue
        if not written or written < 0:
            raise OSError("file write made no progress")
        if written > len(view):
            raise OSError("file write reported too many bytes")
        view = view[written:]


# --- Paths (§3.5) ---

_RESERVED = re.compile(r"(con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³]|conin\$|conout\$) *(\..*)?", re.I)


def path_ok(path: str, windows: bool = os.name == "nt") -> bool:
    if not 1 <= len(path.encode()) <= 1024 or re.search(r"[\x00-\x1f\x7f\\]", path):
        return False
    if re.match(r"[A-Za-z]:", path):
        return False
    parts = path.split("/")
    if any(p in ("", ".", "..") for p in parts) or parts[0].lower() == PARTIALS:
        return False
    # Windows reads these names as something else.
    return not windows or not any(re.search(r'[:<>"|?*]|[ .]$', p) or _RESERVED.fullmatch(p) for p in parts)


def link_target(path: str, target: str, max_path_bytes: int) -> bool:
    """Whether a link at `path` may point at `target` (§11.4)."""
    if not 1 <= len(target.encode()) <= max_path_bytes or re.search(r"[\x00-\x1f\x7f\\]", target):
        return False  # rule 1
    if target.startswith("/") or re.match(r"[A-Za-z]:", target):
        return False  # rule 2: absolute
    parts = target.split("/")
    up = len(parts) - len(list(dropwhile(lambda p: p == "..", parts)))
    rest = parts[up:]
    if any(p in ("", ".", "..") for p in rest):
        return False  # rules 3 and 4: `..` only at the start
    folders = path.split("/")[:-1]
    if up >= len(folders):
        return False  # rule 5: out of the item's top folder, or a link at the top
    lands = folders[: len(folders) - up] + rest
    # Rule 6: any name, wherever it stands.
    return all(fold(p) != fold(PARTIALS) for p in lands)


def executable(mode: int) -> int:
    """The mode of a file that may run: execute where there is read, never set-user-ID (§11.4)."""
    mode &= 0o666
    return mode | (mode & 0o444) >> 2


def may_run(fd: int, item: dict):
    """Gives an open, finished file execute bits where it has read bits, before its final name, if
    its item says so and that was allowed (§11.4). By handle, so no name swapped in gets them."""
    if item.get("x-exec"):
        os.fchmod(fd, executable(os.fstat(fd).st_mode))


def numbered(path: str, n: int) -> str:
    """`a/b.txt` -> `a/b (2).txt`; n = 1 is the path itself."""
    if n == 1:
        return path
    folder, slash, name = path.rpartition("/")
    stem, ext = os.path.splitext(name)
    return f"{folder}{slash}{stem} ({n}){ext}"


def fold(name: str) -> str:
    """Equal for two names that some system takes for one: Unicode form and case do not count."""
    same = unicodedata.normalize("NFD", name).upper().casefold()
    return unicodedata.normalize("NFD", same)


def without_clashes(paths: list[str]) -> list[str]:
    """Gives a path that some system takes for an earlier one a name of its own. Where a folder
    has a file's name, `Peer._move` finds another one on the disk."""
    taken, out, last = set(), [], {}
    for path in paths:
        n = last.get(fold(path), 1)
        while fold(numbered(path, n)) in taken:
            n += 1
        last[fold(path)] = n
        out.append(numbered(path, n))
        taken.add(fold(out[-1]))
    return out


def too_long(root: str, path: str) -> bool:
    """Whether other programs on Windows could not open `path` below `root` (v2 §6.3).

    Room for a number on a taken name counts too: else the answer would say that it is taken.
    """

    def units(text):
        return len(text.encode("utf-16-le")) // 2

    *folders, name = path.split("/")
    length = units(root.removeprefix("\\\\?\\")) + sum(units(f) + 8 for f in folders)
    return length > 247 or length + units(name) + 8 > 259


def distinct(chosen: list[tuple[str, str]]) -> list[str]:
    """A name of its own for each (name, full path): the same in any order (v2 §6.3)."""
    wanted, taken, out = {name for name, _ in chosen}, set(), {}
    for name, full in sorted(chosen, key=lambda c: c[1]):
        n = 1
        while (new := numbered(name, n)) in taken or (n > 1 and new in wanted):
            n += 1
        taken.add(new)
        out[full] = new
    return [out[full] for _, full in chosen]


def item_digest(item: dict) -> str:
    """Enough to see whether a retry offers the same item (§3.7), without its name."""
    fields = [item.get(k) for k in ("id", "kind", "path", "size", "modified_ms", "text")]
    return blake3(json.dumps(fields).encode()).hexdigest()


# --- Tokens (§3.4) ---


def new_token() -> str:
    return "pdt_" + base64.urlsafe_b64encode(secrets.token_bytes(32)).decode().rstrip("=")


def token_secret(token: str) -> bytes:
    if not re.fullmatch(r"pdt_[A-Za-z0-9_-]{43}", token):
        raise ValueError("not a PeerDrop token")
    secret = base64.urlsafe_b64decode(token[4:] + "=")
    if base64.urlsafe_b64encode(secret).decode().rstrip("=") != token[4:]:
        raise ValueError("not a PeerDrop token")
    return secret


def token_id(secret: bytes) -> str:
    return blake3(b"peerdrop/token-id/v1\0" + secret).digest()[:8].hex()


def token_mac(secret: bytes, challenge: str, issuer: str, holder: str, operation: str) -> str:
    parts = [bytes.fromhex(challenge), issuer.encode(), holder.encode(), operation.encode()]
    message = b"peerdrop/auth/v1\0" + b"".join(struct.pack(">H", len(p)) + p for p in parts)
    return blake3(message, key=secret).hexdigest()


def same_mac(a: str, b: str) -> bool:
    """`b` comes from the other peer, and `compare_digest` raises for text that is not ASCII."""
    return b.isascii() and hmac.compare_digest(a, b)


# --- Links (§4.3) ---


@dataclass
class Link:
    peer: str
    mode: str
    relays: list[str]
    addrs: list[str]
    token: str | None = field(repr=False)


def parse_link(link: str) -> Link:
    match = re.fullmatch(r"peerdrop://v1/([0-9a-f]{64})(?:\?([^#]*))?(?:#(.*))?", link.strip())
    if not match:
        raise ValueError("not a PeerDrop v1 link")
    peer, query, token = match.groups()
    out = Link(peer, "push", [], [], token or None)
    if out.token:
        token_secret(out.token)
    for part in filter(None, (query or "").split("&")):
        name, _, value = part.partition("=")
        if re.search(r"%(?![0-9A-Fa-f]{2})", value):
            raise ValueError("broken escape in the link")
        value = unquote(value, errors="strict")
        if name == "m":
            if value not in ("push", "pull"):
                raise ValueError("unknown mode in the link")
            out.mode = value
        elif name == "r":
            out.relays.append(value)
        elif name == "a":
            host, _, port = value.rpartition(":")
            if host.startswith("[") and host.endswith("]"):
                ipaddress.IPv6Address(host[1:-1])
            else:
                ipaddress.IPv4Address(host)
            if not re.fullmatch(r"[0-9]{1,5}", port) or not 0 < int(port) < 65536:
                raise ValueError("bad port in the link")
            out.addrs.append(value)
    return out


def format_link(link: Link) -> str:
    query = [f"m={link.mode}"]
    query += [f"r={quote(r, safe='')}" for r in link.relays]
    query += [f"a={quote(a, safe='')}" for a in link.addrs]
    return f"peerdrop://v1/{link.peer}?{'&'.join(query)}" + (f"#{link.token}" if link.token else "")


# --- Data streams (§3.3) ---


class ItemFailed(Exception):
    """One file did not make it. `reason` is an item reason code."""

    def __init__(self, reason):
        super().__init__(reason)
        self.reason = reason


def data_header(transfer: str, item: str, offset: int, body_len: int) -> bytes:
    t, i = transfer.encode(), item.encode()
    return b"PDD1\0" + struct.pack(f">H{len(t)}sH{len(i)}sQQ", len(t), t, len(i), i, offset, body_len)


async def read_data_header(read) -> tuple[str, str, int, int]:
    """Transfer id, item id, offset and body length."""
    if await read_exact(read, 5) != b"PDD1\0":
        raise ItemFailed("not_received")
    ids = []
    for _ in range(2):
        (length,) = struct.unpack(">H", await read_exact(read, 2))
        if not 1 <= length <= 64:
            raise ItemFailed("not_received")
        ids.append((await read_exact(read, length)).decode("ascii", "replace"))
    offset, body_len = struct.unpack(">QQ", await read_exact(read, 16))
    return ids[0], ids[1], offset, body_len


async def read_file_body(read, body_len: int | None, item: dict, offset: int, hasher, write, unpack=None) -> None:
    """Passes the file's bytes to `write` and checks them. `hasher` holds the first `offset` bytes.
    `unpack` reads a packed body (v2 §11.6) and returns its trailer.

    Returns only if the file passed every check; only then may the caller save it.
    """
    size = item.get("size")
    if body_len != size - offset if size is not None else offset != 0:
        raise ItemFailed("not_received")
    try:
        if unpack:
            trailer = await unpack(read, body_len, hasher, write)
        elif size is None and body_len == UNKNOWN_LENGTH:
            trailer = b""  # the last 32 bytes so far
            while data := await read(CHUNK):
                data = trailer + data
                body, trailer = data[:-32], data[-32:]
                if body:
                    write(body)
                    hasher.update(body)
        else:
            left = body_len
            while left:
                data = await read(min(left, CHUNK))
                if not data:
                    raise EOFError
                write(data)
                hasher.update(data)
                left -= len(data)
            trailer = await read_exact(read, 32)
            if await read(1):
                raise ItemFailed("not_received")
    except EOFError:
        raise ItemFailed("not_received") from None
    if len(trailer) != 32:
        raise ItemFailed("not_received")
    if trailer != hasher.digest() or item.get("blake3") not in (None, trailer.hex()):
        raise ItemFailed("hash_mismatch")
