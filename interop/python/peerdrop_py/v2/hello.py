"""The greeting (§4.1), and the limits in it (§4.5)."""

import secrets

from ..rules import MAX_INT, Malformed, _hex64, _int, _str
from . import capability
from .frames import PROTOCOL, FrameLimits, fields, listed, short
from .link import address
from .route import POLICIES

OURS = {
    "max_control_bytes": 65_536,
    "max_list_bytes": 2_097_152,
    "max_items_per_page": 10_000,
    "max_total_items": 250_000,
    "max_concurrent_streams": 4,
    "max_concurrent_transfers": 4,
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
    if _str(v) not in POLICIES:
        raise Malformed("no route policy")
    return v


def _protocol(v):
    if _int(v) != PROTOCOL:
        raise Malformed("another protocol")
    return v


def _capability(v):
    if not short(64)(v):
        raise Malformed("an empty capability")
    return v


_labels = {
    "type": _str,
    "app?": short(256), "app_version?": short(256), "device_name?": short(256), "device_kind?": short(64),
}  # fmt: skip


def _place(v):
    try:
        return address(_str(v))
    except ValueError as e:
        raise Malformed("no address and port") from e


# one person's yes to a pairing (§11.3), with the proof of a link's secret if it had one, and where
# its device listens with `lan-tcp`
pair = fields(_labels | {"auth?": fields({"token_id": _str, "mac": _str}), "x-lan-tcp?": listed(_place, 0, 16)})
_about = _labels | {"protocol": _protocol, "capabilities": listed(_capability, 0, 64)}
profile = fields(_about)  # the answer to a `probe` (§10.2)
_hello = fields(_about | {"limits": _limits, "route_policy": _policy, "challenge?": _hex64})


def hello(v):
    out = _hello(v)
    if "token" in out["capabilities"] and "challenge" not in out:
        raise Malformed("a token without a challenge")
    if "multi_transfer" in out["capabilities"] and "max_concurrent_transfers" not in out["limits"]:
        raise Malformed("several transfers without a limit")
    return out


def ours(about=None, route_policy="auto", compress=False, small_batch=False) -> dict:
    """This peer's own. Without `about` it names neither this peer nor its device, as an
    acceptor needs, and both sides of a meeting by code until the code is confirmed. The
    `challenge` is for `token`, and new for every session (§8.3). `compress` lists `x-compress-zstd`
    if this Python can (§11.6); `small_batch` lists `x-small-batch` (§11.9)."""
    return {
        "type": "hello", "protocol": PROTOCOL, "capabilities": capability.ours(compress, small_batch), "limits": OURS,
        "route_policy": route_policy, "challenge": secrets.token_hex(32), **(about or {}),
    }  # fmt: skip


def profile_of(about: dict) -> dict:
    """The answer to the `probe` of a peer that may see this one (§10.2)."""
    return {"type": "profile", "protocol": PROTOCOL, "capabilities": capability.ours(), **about}
