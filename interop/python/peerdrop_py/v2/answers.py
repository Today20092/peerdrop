"""Every message on the way from an offer to its results (§6.4 to §6.8)."""

from itertools import pairwise

from ..rules import DECLINES, ITEM_REASONS, STATUSES, Malformed, _hex64, _int, _str, valid_id
from . import bao
from .frames import code, fields, listed

_pages = {
    "delivery_id?": valid_id, "snapshot_blake3?": _hex64, "page_index?": _int, "total_pages?": _int,
}  # fmt: skip


def _paged(out):
    """All fields of a page, or none but the delivery."""
    there = [k in out for k in ("snapshot_blake3", "page_index", "total_pages")]
    if any(there) and not (
        all(there) and "delivery_id" in out and out["page_index"] < out["total_pages"]
    ):
        raise Malformed("half a page")
    return out


def _same(message, offer):
    if message["transfer_id"] != offer["transfer_id"]:
        raise Malformed("another transfer")


def _not_paged(message):
    if "page_index" in message:
        raise Malformed("a page for an offer that had none")


# --- accept and decline (§6.4) ---


def _group_range(v):
    if not isinstance(v, list) or len(v) != 2 or not _int(v[0]) < _int(v[1]):
        raise Malformed("not a range")
    return tuple(v)


def ranges(v):
    """Ranges of chunk groups: in order, and none over another (§7.4)."""
    out = listed(_group_range, 1, bao.MAX_RANGES)(v)
    if any(one[1] > other[0] for one, other in pairwise(out)):
        raise Malformed("ranges out of order")
    return out


_want = fields({"id": valid_id, "offset?": _int, "prefix_blake3?": _hex64, "ranges?": ranges})
_accept = fields({"type": _str, "transfer_id": valid_id, "items": listed(_want), **_pages})


def accept(v):
    out = _accept(v)
    if any(i.get("offset") and "prefix_blake3" not in i for i in out["items"]):
        raise Malformed("an offset without the digest of what is there")
    if any("ranges" in i and ("offset" in i or "prefix_blake3" in i) for i in out["items"]):
        raise Malformed("both ranges and an offset")
    return _paged(out)


def fits(want: dict, item: dict) -> bool:
    """Whether the item has what is asked of it."""
    if "ranges" in want:
        check_ranges(want["ranges"], item)
    seekable = item["kind"] == "file" and item.get("seekable", True)
    return want.get("offset", 0) <= (item.get("size", 0) if seekable else 0)


def check_ranges(asked: list, item: dict):
    """Whether the item can be fetched by them (§7.4)."""
    seekable = item["kind"] == "file" and item.get("seekable", True)
    if not seekable or "blake3" not in item or "size" not in item:
        raise Malformed("ranges of an item that has none")
    if asked[-1][1] > bao.groups(item["size"]):
        raise Malformed("a range outside of the file")


range_request = fields({
    "type": _str, "transfer_id": valid_id, "item_id": valid_id, "ranges": ranges,
})  # fmt: skip


def check_accept(message: dict, offer: dict):
    """Whether it asks only for what `offer` has, once each."""
    _same(message, offer)
    _not_paged(message)
    left = {i["id"]: i for i in offer["items"]}
    for want in message["items"]:
        item = left.pop(want["id"], None)
        if not item:
            raise Malformed("an item that was not offered, or twice")
        if not fits(want, item):
            raise Malformed("an offset outside of the file")


decline = fields({
    "type": _str, "transfer_id?": valid_id,
    "reason": code(DECLINES | {"manifest_invalid", "route_policy"}, "internal"),
})  # fmt: skip

# --- progress, pause and cancel (§6.6, §6.7) ---

_moving = fields({
    "id": valid_id, "bytes_done": _int, "bytes_verified?": _int,
    "phase": code({"verifying_existing", "committing", "paused"}, "transferring"),
})  # fmt: skip
_progress = fields({
    "type": _str, "transfer_id": valid_id, "items?": listed(_moving, 1, 64), "phase?": _str,
})  # fmt: skip


def progress(v):
    out = _progress(v)
    if out.get("phase", "waiting_consent") != "waiting_consent":
        raise Malformed("a phase of the whole transfer that does not exist")
    if ("items" in out) == ("phase" in out):
        raise Malformed("progress needs exactly one of items or phase")
    return out


pause = fields({
    "type": _str, "transfer_id": valid_id, "item_ids?": listed(valid_id), "reason": code(
        {"route_policy", "backgrounded", "network_changing", "storage_pressure"}, "user_paused"
    ),
})  # fmt: skip
cancel = fields({
    "type": _str, "transfer_id": valid_id, "item_ids?": listed(valid_id),
    "reason": code({"user_cancelled", "timeout"}, "internal"),
})  # fmt: skip

# --- complete (§6.8) ---

_raw_result = fields({
    "id": valid_id, "status": code(STATUSES | {"paused", "unknown", "unconfirmed"}, "failed"),
    "reason?": code(ITEM_REASONS, "not_saved"),
})  # fmt: skip


def _result(v):
    out = _raw_result(v)
    if out["status"] in ("unknown", "unconfirmed"):
        raise Malformed("not a result")
    if out["status"] != "failed":
        out.pop("reason", None)
    elif "reason" not in out:
        if v["status"] == "failed":
            raise Malformed("a failure without a reason")
        out["reason"] = "not_saved"
    return out


_complete = fields({"type": _str, "transfer_id": valid_id, "items": listed(_result), **_pages})


def complete(v):
    return _paged(_complete(v))


# --- delivery_check (§9.5) ---


def _status(v):
    out = _raw_result(v)
    return {"id": out["id"], "status": "unknown"} if out["status"] == "unknown" else _result(v)


delivery_check = fields({"type": _str, "delivery_id": valid_id})
_delivery_status = fields({
    "type": _str, **_pages, "delivery_id": valid_id, "items?": listed(_status),
    "state": code({"ended", "active"}, "unknown"),
})  # fmt: skip


def delivery_status(v):
    out = _paged(_delivery_status(v))
    if (out["state"] == "ended") != ("items" in out) or "items" not in out and "page_index" in out:
        raise Malformed("not the items of a delivery that ended")
    return out


def check_status(pages: list[dict], delivery: str):
    """Whether the last of these goes on with the answer about `delivery`."""
    page, first = pages[-1], pages[0]
    if page["type"] != "delivery_status" or page["delivery_id"] != delivery:
        raise Malformed("no delivery_status")
    if page.get("page_index", 0) != len(pages) - 1 or any(
        page.get(k) != first.get(k) for k in ("snapshot_blake3", "total_pages")
    ):
        raise Malformed("not the next page")
    if "page_index" not in page:
        ids = [i["id"] for i in page.get("items", ())]
        if len(set(ids)) < len(ids):
            raise Malformed("an item twice")
        return
    # Pages have one order, so that it is enough to look at the end of the last one.
    ids = [i["id"] for p in pages[-2:] for i in p["items"]]
    if any(a >= b for a, b in zip(ids, ids[1:])):
        raise Malformed("an item twice, or out of order")


def check_complete(message: dict, offer: dict):
    """Whether it names every offered item, once each."""
    _same(message, offer)
    _not_paged(message)
    if sorted(i["id"] for i in message["items"]) != sorted(i["id"] for i in offer["items"]):
        raise Malformed("complete does not name every item once")


def claim(
    item: dict, whole: bool | None, result: dict | None, halt: str | None, retry: bool
) -> dict:
    """What the file sender may say of an item.

    `whole`: whether it was sent to its end, or None if it was not accepted. `halt`: how either
    side stopped it. `retry`: an earlier attempt may have delivered it.
    """
    if result:
        end = {k: result[k] for k in ("status", "reason") if k in result}
        # A stream of unknown length that this side cut short has a wrong digest, and nothing
        # else is wrong (§7.3).
        if whole is False and "size" not in item and end.get("reason") == "hash_mismatch":
            end["reason"] = "not_received"
    elif whole is None:
        end = {"status": "unconfirmed" if retry else "skipped"}
    else:
        end = {"status": "unconfirmed" if whole else "not_delivered"}
    # The reset of a stream can overtake the word that stopped it, and a peer without `pause` gets
    # no such word.
    if halt and (end["status"] == "not_delivered" or end.get("reason") == "not_received"):
        end = {"status": "cancelled" if halt == "cancel" else "paused"}
    return end
