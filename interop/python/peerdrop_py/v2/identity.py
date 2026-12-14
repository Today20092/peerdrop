"""Who the other peer is (§8.1), and what it says about itself (§4.1)."""

import re
import unicodedata

from blake3 import blake3

KINDS = {"desktop", "phone", "tablet", "web", "cli", "service", "other"}
# Bidirectional overrides and zero-width characters: they can disguise a name.
DISGUISES = re.compile(
    "[\u00ad\u061c\u180e\u200b-\u200f\u202a-\u202e\u2060-\u206f"
    "\ufeff\ufff9-\ufffb\U000e0001\U000e0020-\U000e007f]"
)


def fingerprint(peer_id: str) -> str:
    """A peer's key in a form that two people can compare. It proves nothing about a session."""
    hasher, groups, at = blake3(b"peerdrop/fingerprint/v2\0" + bytes.fromhex(peer_id)), [], 0
    while len(groups) < 3:
        word = int.from_bytes(hasher.digest(length=4, seek=at), "big")
        at += 4
        # The words above are no whole round of 10000, and would favour the low groups.
        if word < 4_294_960_000:
            groups.append(f"{word % 10_000:04}")
    return "-".join(groups)


def _shown(text: str) -> str:
    visible = (c for c in DISGUISES.sub("", text) if unicodedata.category(c) != "Cc")
    return "".join(visible).strip()[:64]


def labels(hello: dict) -> dict:
    """How a peer describes itself, fit to show. Never proof of who it is: show it apart from the
    fingerprint."""
    out = {k: _shown(hello[k]) for k in ("app", "app_version", "device_name") if k in hello}
    if "device_kind" in hello:
        out["device_kind"] = hello["device_kind"] if hello["device_kind"] in KINDS else "other"
    return {k: v for k, v in out.items() if v}
