"""Which paths a peer allows (§5), and whether a connection has one."""

import asyncio
import ipaddress
from typing import NamedTuple

CONTROL_PATH = 10  # seconds a session may look for a path it may stay on (§5.2, step 1)
PAYLOAD_PATH = 30  # seconds a sender may look for a path for file bytes (§5.2, step 2)

NONE, PRIVATE, ALL = frozenset(), frozenset({"private"}), frozenset({"private", "public"})
LOCAL = [
    ipaddress.ip_network(n)
    for n in ("127.0.0.0/8", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "169.254.0.0/16",
              "::1/128", "fc00::/7", "fe80::/10")
]  # fmt: skip


class Permissions(NamedTuple):
    """What a policy permits, or two of them together: the four columns of §5.1."""

    public_lookup: frozenset
    signaling_relay: frozenset
    direct_paths: frozenset  # of "lan" and "other"
    payload_relay: frozenset

    def both(self, other: "Permissions") -> "Permissions":
        """What both allow, column by column (§5.2)."""
        return Permissions(*(a & b for a, b in zip(self, other)))

    def control_on(self, path: str) -> bool:
        """Whether the connection may stay on such a path, named as by `kind`."""
        return self._on(path, self.signaling_relay)

    def payload_on(self, path: str) -> bool:
        """Whether file bytes may use such a path."""
        return self._on(path, self.payload_relay)

    def _on(self, path, relays):
        where, how = path.split("_")
        return where in (relays if how == "relay" else self.direct_paths)


ANY, LAN = frozenset({"lan", "other"}), frozenset({"lan"})
POLICIES = {
    "auto": Permissions(ALL, ALL, ANY, ALL),
    "direct_only": Permissions(ALL, ALL, ANY, NONE),
    "local_only": Permissions(NONE, NONE, LAN, NONE),
    "private_only": Permissions(PRIVATE, PRIVATE, ANY, PRIVATE),
}


def honoured(policy: str) -> bool:
    """Whether this peer, which runs `auto`, can keep a session with a peer of this policy.

    shortcut: `private_only` is refused, as this peer has no list of private relays to judge by;
    allow it once there is one (#14).
    """
    return policy != "private_only"


def kind(address: str, is_ip: bool) -> str:
    """Where a path runs. Without a list of private ones, every relay is public."""
    if not is_ip:
        return "public_relay"
    ip = ipaddress.ip_address(address.rpartition(":")[0].strip("[]"))
    ip = getattr(ip, "ipv4_mapped", None) or ip
    return "lan_direct" if any(ip in network for network in LOCAL) else "other_direct"


async def reached(conn, within, allowed) -> bool:
    """Waits until the connection has a path that `allowed` takes. False if none came in time."""
    try:
        async with asyncio.timeout(within):
            while not any(allowed(kind(p.remote_addr, p.is_ip)) for p in conn.paths()):
                await asyncio.sleep(0.1)
    except TimeoutError:
        return False
    return True
