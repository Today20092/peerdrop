"""Every control message this peer knows. The type of a capability that it does not have is as
malformed as an unknown one (§4.3), so it is not here. One that only the other peer lacks is refused
by `session`."""

from ..rules import Malformed, _str
from . import answers, frames, holding, meet, preview
from .hello import hello, pair, profile
from .offer import fetch, manifest_ack, offer

CHECKS = {
    "probe": frames.fields({"type": _str}),
    "refused": frames.fields({"type": _str, "reason": frames.code({"busy"}, "not_discoverable")}),
    "profile": profile,
    "hello": hello,
    "offer": offer,
    "fetch": fetch,
    "manifest_ack": manifest_ack,
    "accept": answers.accept,
    "range_request": answers.range_request,
    "decline": answers.decline,
    "progress": answers.progress,
    "pause": answers.pause,
    "cancel": answers.cancel,
    "complete": answers.complete,
    "delivery_check": answers.delivery_check,
    "delivery_status": answers.delivery_status,
    # Only with an experiment of §11.2. Elsewhere they are out of place.
    "x-pake-share": meet.share,
    "x-pake-confirm": meet.confirm,
    "x-pair": pair,  # §11.3
    # Only in a fetch with x-preview (§11.5).
    "x-preview_request": preview.request,
    "x-preview_data": preview.data,
    "x-peerdrop-hold": holding.message,  # §11.11
}


def needs(message: dict) -> list[str]:
    """The capabilities without which it is malformed (§4.3)."""
    kind = message["type"]
    paged = kind == "manifest_ack" or "page_index" in message
    delivery = kind in ("delivery_check", "delivery_status")
    items = message["items"] if kind == "accept" else ()
    ranges = kind == "range_request" or any("ranges" in i for i in items)
    pause = kind == "pause" or kind == "cancel" and "item_ids" in message
    offered = message["items"] if kind == "offer" else ()
    needs = {
        "fetch": kind == "fetch", "paged_manifest": paged, "delivery": delivery,
        "bao_ranges": ranges, "pause": pause, "x-preview": kind.startswith("x-preview_"),
        "x-peerdrop-hold": kind == "x-peerdrop-hold" or "x-peerdrop-hold" in message,
        "x-exec-mode": any("x-exec" in i for i in offered),  # §11.4
        "x-symlink": any(i["kind"] == "x-symlink" for i in offered),
        "x-text-intent": any("x-text-intent" in i for i in offered),  # §11.10
    }  # fmt: skip
    return [name for name, needed in needs.items() if needed]


def decode(payload: bytes, limits: frames.FrameLimits) -> dict:
    """A checked message: only fields this peer knows, and later codes as their fallback."""
    raw = frames.parse(payload)
    kind = raw.get("type")
    if not isinstance(kind, str) or kind not in CHECKS:
        raise Malformed("unknown type")
    if len(payload) > (limits.lists if kind in frames.LIST_TYPES else limits.control):
        raise Malformed("frame too long")
    return CHECKS[kind](raw)
