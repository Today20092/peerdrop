"""The greeting: what both peers can do, can take and allow (§4.1, §4.3, §4.5, §5)."""

from ..rules import MAX_INT, Malformed, _hex64, _int, _str
from .frames import PROTOCOL, FrameLimits, fields, listed, short

CAPABILITIES = []
OURS = {
    "max_control_bytes": 65_536,
    "max_list_bytes": 2_097_152,
    "max_items_per_page": 10_000,
    "max_total_items": 10_000,
    "max_concurrent_streams": 4,
    "max_path_bytes": 1024,
}


def _between(floor, ceiling):
    def check(v):
        if not floor <= _int(v) <= ceiling:
            raise Malformed("a limit out of its range")
        return v

    return check


_limits = fields({
    "max_control_bytes": _between(4096, 65_536), "max_list_bytes": _between(65_536, 2_097_152),
    "max_items_per_page": _between(1, 10_000), "max_total_items": _between(1, 250_000),
    "max_concurrent_streams": _between(1, 64), "max_concurrent_transfers?": _between(1, 16),
    "max_path_bytes": _between(255, 1024), "max_file_bytes?": _between(1, MAX_INT),
    "max_transfer_bytes?": _between(1, MAX_INT),
})  # fmt: skip


def effective(one: dict, other: dict) -> dict:
    """The smaller of each pair, which binds both peers."""
    return {k: min(x[k] for x in (one, other) if k in x) for k in one | other}


def frame_limits(limits: dict) -> FrameLimits:
    return FrameLimits(limits["max_list_bytes"], limits["max_control_bytes"])


def _policy(v):
    if _str(v) not in ("auto", "direct_only", "local_only", "private_only"):
        raise Malformed("no route policy")
    return v


def honoured(policy: str) -> bool:
    """Whether this peer, which runs `auto`, can keep a session with a peer of this policy.

    shortcut: `private_only` is refused, as this peer has no list of private relays to judge by;
    allow it once route policies are enforced here.
    """
    return policy != "private_only"


def _protocol(v):
    if _int(v) != PROTOCOL:
        raise Malformed("another protocol")
    return v


def _capability(v):
    if not short(64)(v):
        raise Malformed("an empty capability")
    return v


_hello = fields({
    "type": _str, "protocol": _protocol, "capabilities": listed(_capability, 0, 64),
    "limits": _limits, "route_policy": _policy, "challenge?": _hex64, "app?": short(256),
    "app_version?": short(256), "device_name?": short(256), "device_kind?": short(64),
})  # fmt: skip


def hello(v):
    out = _hello(v)
    if "token" in out["capabilities"] and "challenge" not in out:
        raise Malformed("a token without a challenge")
    if "multi_transfer" in out["capabilities"] and "max_concurrent_transfers" not in out["limits"]:
        raise Malformed("several transfers without a limit")
    return out


def ours(about=None) -> dict:
    """This peer's own. An acceptor leaves its labels (`about`) out."""
    return {
        "type": "hello", "protocol": PROTOCOL, "capabilities": CAPABILITIES, "limits": OURS,
        "route_policy": "auto", **(about or {}),
    }  # fmt: skip
