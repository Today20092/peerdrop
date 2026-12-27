"""Previews, `x-preview` (§11.5): the two messages, and the header rules that a picture passes
before it is sent or shown. Nothing here decodes a picture: a preview is the file itself."""

import asyncio
import base64
import binascii
import contextvars
import struct

from ..rules import Lost, Malformed, _str, valid_id
from . import frames

MAX_BYTES = 40960
MAX_SIDE = 8192
MAX_PIXELS = 4194304  # 32 MiB for a decoder, at 8 bytes a pixel of 16-bit RGBA
MAX_ITEMS = 8  # ids in one request
PER_SESSION = 64  # files that one session gets read for previews, whatever their answer
READ_WITHIN = 10  # seconds the request waits for the read
AT_ONCE = 2  # previews that a sender prepares at once, over all its sessions
PNG = b"\x89PNG\r\n\x1a\n"
FORMATS = ("jpeg", "png", "webp")
REASONS = ("unauthorized", "unsupported", "too_large", "busy", "internal")


class Refused(Exception):
    def __init__(self, reason):
        super().__init__(reason)
        self.reason = reason


def check(data: bytes) -> dict:
    """What the header of `data` shows: its format, width and height. Raises `Refused`."""
    if data.startswith(PNG):
        format, read = "png", _png
    elif data.startswith(b"\xff\xd8\xff"):
        format, read = "jpeg", _jpeg
    elif data[:4] == b"RIFF" and data[8:12] == b"WEBP":
        format, read = "webp", _webp
    else:
        raise Refused("unsupported")
    try:
        width, height, animated = read(data)
    except (IndexError, struct.error, ValueError):
        raise Refused("unsupported") from None
    if not width or not height:
        raise Refused("unsupported")
    if animated or width > MAX_SIDE or height > MAX_SIDE or width * height > MAX_PIXELS:
        raise Refused("too_large")
    if len(data) > MAX_BYTES:
        raise Refused("too_large")
    return {"format": format, "width": width, "height": height}


def _fits(data, end):
    if end > len(data):
        raise ValueError("a chunk longer than the file")


def _png(data):
    at = len(PNG)
    length, kind = struct.unpack_from(">I4s", data, at)
    if length != 13 or kind != b"IHDR":
        raise ValueError("no IHDR")
    width, height = struct.unpack_from(">II", data, at + 8)
    at, animated = at + 8 + 13 + 4, False
    while True:
        length, kind = struct.unpack_from(">I4s", data, at)
        end = at + 8 + length + 4
        _fits(data, end)
        if kind == b"IDAT":
            return width, height, animated
        if kind == b"IEND":
            raise ValueError("no data")
        animated |= kind == b"acTL"
        at = end


def _jpeg(data):
    at = 2
    while True:
        if data[at] != 0xFF:
            raise ValueError("no marker")
        while data[at + 1] == 0xFF:
            at += 1
        code, at = data[at + 1], at + 2
        if code == 0x01 or 0xD0 <= code <= 0xD7:
            continue
        if code == 0xDA:
            raise ValueError("the scan came before the frame")
        (length,) = struct.unpack_from(">H", data, at)
        if length < 2:
            raise ValueError("a short segment")
        _fits(data, at + length)
        if 0xC0 <= code <= 0xCF and code not in (0xC4, 0xC8, 0xCC):
            if length < 8:
                raise ValueError("a frame too short for its size")
            height, width = struct.unpack_from(">HH", data, at + 3)
            return width, height, False
        at += length


def _webp(data):
    def chunk(at):
        kind, length = struct.unpack_from("<4sI", data, at)
        _fits(data, at + 8 + length)
        return kind, data[at + 8 : at + 8 + length], at + 8 + length + length % 2

    kind, body, after = chunk(12)
    if kind in (b"VP8 ", b"VP8L"):
        return *_frame(kind, body), False
    if kind == b"VP8X":
        animated = bool(body[0] & 0x02)
        width = 1 + int.from_bytes(body[4:7], "little")
        height = 1 + int.from_bytes(body[7:10], "little")
        if len(body) < 10:
            raise ValueError("a short VP8X")
        inside = None  # the size of the first picture in it
        while True:  # a chunk that does not fit ends the walk
            try:
                kind, body, after = chunk(after)
            except (struct.error, ValueError):
                break
            animated |= kind in (b"ANIM", b"ANMF")
            if inside is None and kind in (b"VP8 ", b"VP8L"):
                inside = _frame(kind, body)
        # A decoder may go by the picture, not by the canvas.
        if not animated and inside != (width, height):
            raise ValueError("a canvas that is not the size of its picture")
        return width, height, animated
    raise ValueError("no picture first")


def _frame(kind, body):
    """Width and height of a `VP8 ` or `VP8L` chunk."""
    if kind == b"VP8 ":
        if body[3:6] != b"\x9d\x01\x2a":
            raise ValueError("no start code")
        width, height = struct.unpack_from("<HH", body, 6)
        return width & 0x3FFF, height & 0x3FFF
    if body[0] != 0x2F:
        raise ValueError("no signature")
    (bits,) = struct.unpack_from("<I", body, 1)
    return 1 + (bits & 0x3FFF), 1 + (bits >> 14 & 0x3FFF)


# --- messages -----------------------------------------------------------------


def _unique(ids):
    if len(set(ids)) != len(ids):
        raise Malformed("an id twice")
    return ids


_request = frames.fields({"type": _str, "transfer_id": valid_id, "items": frames.listed(valid_id, 1, MAX_ITEMS)})


def request(v) -> dict:
    out = _request(v)
    _unique(out["items"])
    return out


def _side(n):
    if type(n) is not int or not 1 <= n <= MAX_SIDE:
        raise Malformed("not a side")
    return n


_data = frames.fields({
    "type": _str, "transfer_id": valid_id, "item_id": valid_id, "format?": frames.code(FORMATS, None),
    "width?": _side, "height?": _side, "data?": _str, "reason?": frames.code(REASONS, "internal"),
})  # fmt: skip


def data(v) -> dict:
    out = _data(v)
    picture = [k for k in ("format", "width", "height", "data") if k in out]
    if "reason" in out:
        if picture:
            raise Malformed("a picture and a reason")
        return out
    if len(picture) != 4 or out["format"] is None:
        raise Malformed("neither a picture nor a reason")
    decoded(out["data"])
    return out


def decoded(text) -> bytes:
    if not isinstance(text, str) or len(text) > -(-MAX_BYTES // 3) * 4:
        raise Malformed("too long")
    try:
        data = base64.b64decode(text, validate=True)
    except (binascii.Error, ValueError):
        raise Malformed("not base64") from None
    if base64.b64encode(data).decode() != text:  # bits after the bytes must be 0
        raise Malformed("not base64")
    if not data or len(data) > MAX_BYTES:
        raise Malformed("no picture of a fitting size")
    return data


def answer_of(transfer, id, picture=None, content=b"", reason=None) -> dict:
    out = {"type": "x-preview_data", "transfer_id": transfer, "item_id": id}
    if reason:
        return out | {"reason": reason}
    assert picture is not None, "a picture or a reason"
    return out | picture | {"data": base64.b64encode(content).decode()}


def shown(message) -> tuple[dict, bytes] | str:
    """The picture and its bytes, or why there is none: `internal` for one that fails here."""
    if "reason" in message:
        return message["reason"]
    content = decoded(message["data"])
    try:
        picture = check(content)
    except Refused:
        return "internal"
    if picture != {k: message[k] for k in ("format", "width", "height")}:
        return "internal"
    return picture, content


# --- the sides ----------------------------------------------------------------

_preparing = asyncio.Semaphore(AT_ONCE)


class Budget:
    """What one session may still ask for."""

    def __init__(self, preparing=None):
        self.given, self.preparing = 0, preparing or _preparing

    async def answer(self, transfer, id, opener, size) -> dict:
        """`opener`: what opens the file, if it is a file of this offer. `size`: its size, if it
        says one; a stream without one can be read only once, so it is not read here."""
        if opener is None:
            return answer_of(transfer, id, reason="unauthorized")
        if size is None:
            return answer_of(transfer, id, reason="unsupported")
        if self.given >= PER_SESSION or self.preparing.locked():
            return answer_of(transfer, id, reason="busy")
        if size > MAX_BYTES:
            return answer_of(transfer, id, reason="too_large")
        # A timeout can end our wait while the thread is still reading. The worker
        # owns the slot until the file closes, even when the session goes away.
        await self.preparing.acquire()
        try:
            read = asyncio.get_running_loop().run_in_executor(
                None, contextvars.copy_context().run, _read, opener, MAX_BYTES + 1
            )
        except BaseException:
            self.preparing.release()
            raise
        self.given += 1
        read.add_done_callback(self._finished)
        try:
            async with asyncio.timeout(READ_WITHIN):
                content = await asyncio.shield(read)
        except (OSError, TimeoutError):
            return answer_of(transfer, id, reason="internal")
        try:
            picture = check(content)
        except Refused as e:
            return answer_of(transfer, id, reason=e.reason)
        return answer_of(transfer, id, picture, content)

    def _finished(self, read):
        self.preparing.release()
        if not read.cancelled():
            read.exception()  # observe a late error even if nobody is waiting


def _read(opener, most):
    f = opener()
    try:
        return f.read(most)
    finally:
        f.close()


async def ask(control, transfer, ids) -> list:
    """Asks for previews of `ids`, in requests of 8, and returns (id, picture and bytes or a
    reason) for each. Raises `Cancelled` if the sender takes its offer back meanwhile."""
    seen = []
    ids = list(dict.fromkeys(i for i in ids if _good(i)))  # each once, in order
    lists, control.lists = control.lists, True  # its answer may be as long as a list (§3.1)
    try:
        for start in range(0, len(ids), MAX_ITEMS):
            some = ids[start : start + MAX_ITEMS]
            await control.say({"type": "x-preview_request", "transfer_id": transfer, "items": some})
            for id in some:
                while True:
                    try:
                        async with asyncio.timeout(frames.DATA):
                            message = await control.hear()
                    except TimeoutError:
                        raise Lost from None
                    if message.get("transfer_id") != transfer:
                        raise Malformed("another transfer")
                    if message["type"] == "progress":
                        continue
                    if message["type"] == "cancel" and "item_ids" not in message:
                        raise Cancelled
                    if message["type"] != "x-preview_data" or message["item_id"] != id:
                        raise Malformed("not the next preview")
                    seen.append((id, shown(message)))
                    break
    finally:
        control.lists = lists
    return seen


class Cancelled(Exception):
    pass


def _good(id) -> bool:
    try:
        return bool(valid_id(id))
    except Malformed:
        return False
