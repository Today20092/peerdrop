"""Every control message this peer knows. The type of a capability that it does not have is as
malformed as an unknown one (§4.3), so it is not here."""

from ..rules import Malformed, _str
from . import answers, frames, meet
from .hello import hello, pair, profile
from .offer import offer

CHECKS = {
    "probe": frames.fields({"type": _str}),
    "refused": frames.fields({"type": _str, "reason": frames.code({"busy"}, "not_discoverable")}),
    "profile": profile,
    "hello": hello,
    "offer": offer,
    "accept": answers.accept,
    "decline": answers.decline,
    "progress": answers.progress,
    "cancel": answers.cancel,
    "complete": answers.complete,
    # Only with an experiment of §11.2. Elsewhere they are out of place.
    "x-pake-share": meet.share,
    "x-pake-confirm": meet.confirm,
    "x-pair": pair,  # §11.3
}


def decode(payload: bytes, limits: frames.FrameLimits) -> dict:
    """A checked message: only fields this peer knows, and later codes as their fallback."""
    raw = frames.parse(payload)
    kind = raw.get("type")
    if not isinstance(kind, str) or kind not in CHECKS:
        raise Malformed("unknown type")
    if len(payload) > (limits.lists if kind in frames.LIST_TYPES else limits.control):
        raise Malformed("frame too long")
    return CHECKS[kind](raw)
