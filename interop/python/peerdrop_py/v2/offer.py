"""What the file sender has (§6.1), and where it may go (§6.3)."""

from .. import rules
from ..rules import Malformed, _hex64, _int, _str, valid_id
from .frames import code, fields, listed, never, short


def _bool(v):
    if not isinstance(v, bool):
        raise Malformed("neither true nor false")
    return v


_item = fields({
    "id": valid_id, "kind": code({"file", "dir"}, "unknown"), "path": _str, "size?": _int,
    "seekable?": _bool, "modified_ms?": _int, "mime?": short(256), "blake3?": _hex64,
})  # fmt: skip
_offer = fields({
    "type": _str, "transfer_id": valid_id, "delivery_id?": valid_id,
    "auth?": fields({"token_id": _str, "mac": _str}), "items": listed(_item),
    "manifest?": never, "page_index?": never, "first_item?": never,
})  # fmt: skip


def offer(v):
    out = _offer(v)
    if len({i["id"] for i in out["items"]}) != len(out["items"]):
        raise Malformed("two items with one id")
    return out


def contradicts_itself(items: list[dict]) -> bool:
    """Two items at one path, or a file that is also a folder: the sender's mistake."""
    paths = {i["path"] for i in items}
    folders = {p[:at] for p in paths for at, char in enumerate(p) if char == "/"}
    files = {i["path"] for i in items if i["kind"] == "file"}
    return len(paths) < len(items) or bool(files & folders)


def over_a_cap(items: list[dict], limits: dict) -> bool:
    """Whether a file, or all of them, is over a cap that a peer named (§4.5)."""
    sizes = [i.get("size", 0) for i in items if i["kind"] == "file"]
    unlimited = rules.UNKNOWN_LENGTH
    return (
        max(sizes, default=0) > limits.get("max_file_bytes", unlimited)
        or sum(sizes) > limits.get("max_transfer_bytes", unlimited)
    )  # fmt: skip


def acceptable(item: dict, limits: dict) -> bool:
    """Whether this peer can take it: a kind it knows, at a path it may write."""
    path = item["path"]
    if item["kind"] == "unknown" or len(path.encode()) > limits["max_path_bytes"]:
        return False
    return rules.path_ok(path)
