"""What the file sender has (§6.1), and where it may go (§6.3)."""

from itertools import pairwise

from .. import rules
from ..rules import Malformed, _hex64, _int, _str, valid_id
from . import text_intent
from .frames import code, fields, listed, short

MAX_TOTAL_ITEMS = 250_000


def _bool(v):
    if not isinstance(v, bool):
        raise Malformed("neither true nor false")
    return v


def _kind(v):
    code((), None)(v)
    return v  # also one that is not known: it is hashed as it came (§6.5)


def _from(least, most=rules.MAX_INT):
    def check(v):
        if not least <= _int(v) <= most:
            raise Malformed("a number that can't be")
        return v

    return check


_manifest = fields({
    "pages": _from(1), "total_items": _from(1, MAX_TOTAL_ITEMS), "total_bytes": _int,
    "snapshot_blake3": _hex64,
})  # fmt: skip
_item = fields({
    "id": valid_id, "kind": _kind, "path": _str, "size?": _int,
    "seekable?": _bool, "modified_ms?": _int, "mime?": short(256), "blake3?": _hex64,
    "x-exec?": _bool, "x-target?": short(4096),  # §11.4
    "x-text-intent?": code(text_intent.CODES, text_intent.UNKNOWN),  # §11.10
})  # fmt: skip
_auth = fields({"token_id": _str, "mac": _str})
_offer = fields({
    "type": _str, "transfer_id": valid_id, "delivery_id?": valid_id, "auth?": _auth, "items": listed(_item),
    "manifest?": _manifest, "page_index?": _int, "first_item?": _int, "x-peerdrop-hold?": valid_id,
})  # fmt: skip

_sealed = _from(16, (2**20 + 16) * 2**32)  # from an empty segment to 2^32 full ones (§11.11)


def offer(v):
    out = _offer(v)
    if "x-peerdrop-hold" in out:
        if out.keys() != {"type", "transfer_id", "delivery_id", "items", "x-peerdrop-hold"} or len(out["items"]) != 1:
            raise Malformed("not a private upload")
        item = out["items"][0]
        plain = {"id": "0", "path": "0", "kind": "file", "size": _sealed(item.get("size")), "seekable": True}
        if {"seekable": True} | item != plain:
            raise Malformed("not a sealed file")
    if len({i["id"] for i in out["items"]}) != len(out["items"]):
        raise Malformed("two items with one id")
    for item in out["items"]:
        link = item["kind"] == "x-symlink"
        elsewhere = item["kind"] != "file" and ("x-exec" in item or "x-text-intent" in item)
        if elsewhere or link != ("x-target" in item) or item.get("x-target") == "":
            raise Malformed("a field of §11.4 or §11.10 on the wrong kind")
    # Not paged, page 0, or a later page.
    index, first = out.get("page_index"), out.get("first_item")
    if "manifest" in out:
        good = index == first == 0
    elif index is None and first is None:
        good = True
    else:
        good = bool(index and first) and "auth" not in out and "delivery_id" not in out
    if not good:
        raise Malformed("not one form of an offer")
    return out


fetch = fields({
    "type": _str, "transfer_id": valid_id, "delivery_id?": valid_id, "auth?": _auth,
})  # fmt: skip

manifest_ack = fields({
    "type": _str, "transfer_id": valid_id, "page_index": _int, "next_item": _from(1),
})  # fmt: skip


def contradicts_itself(items: list[dict]) -> bool:
    """Two items at one path, or a file that is also a folder: the sender's mistake."""
    # In this order all that is in a folder comes right behind the folder.
    parts = sorted((i["path"].split("/"), i["kind"]) for i in items)
    return any(
        after[: len(path)] == path and (len(after) == len(path) or kind in ("file", "x-symlink"))
        for (path, kind), (after, _) in pairwise(parts)
    )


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
    path, most = item["path"], limits["max_path_bytes"]
    if item["kind"] not in ("file", "dir", "x-symlink") or len(path.encode()) > most:
        return False
    link = item["kind"] != "x-symlink" or rules.link_target(path, item["x-target"], most)
    return rules.path_ok(path) and link
