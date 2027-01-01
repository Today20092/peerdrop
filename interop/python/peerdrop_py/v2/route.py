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
TAILSCALE = ipaddress.ip_network("fd7a:115c:a1e0::/48")  # in fc00::/7, and not local (§9.1)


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


# What this peer can keep to itself. It never has a relay or a lookup, so it can keep a session with
# a peer of any policy. But `local_only` needs a socket on each local network and no port mapper,
# which iroh for Python does not offer.
ENFORCED = ("auto", "direct_only", "private_only")


def enforced(policy: str) -> str:
    """The policy, if this peer can keep to it. Ask before there is an endpoint (§5.1)."""
    if policy not in ENFORCED:
        raise ValueError(f"this peer cannot enforce the route policy {policy}")
    return policy


def kind(address: str, is_ip: bool) -> str:
    """Where a path runs. Without a list of private ones, every relay is public.

    shortcut: goes by the address alone, as Python can't list the networks of this device: one
    behind a router or an unknown VPN looks local.
    """
    if not is_ip:
        return "public_relay"
    ip = ipaddress.ip_address(address.rpartition(":")[0].strip("[]"))
    ip = getattr(ip, "ipv4_mapped", None) or ip
    local = any(ip in network for network in LOCAL) and ip not in TAILSCALE
    return "lan_direct" if local else "other_direct"


def _kinds(conn) -> list[str]:
    return [kind(p.remote_addr, p.is_ip) for p in conn.paths()]


def local_now(conn) -> bool:
    """Whether a local path (§9.1) is open at this moment."""
    return _runs_on(conn, is_local)


def is_local(path: str) -> bool:
    return path == "lan_direct"


def _runs_on(conn, allowed) -> bool:
    return any(map(allowed, _kinds(conn)))


async def reached(conn, within, allowed) -> bool:
    """Waits until the connection has a path that `allowed` takes. False if none came in time.

    Where every path is allowed there is nothing to wait for (§5.2): on a busy device iroh may list
    no path of a working connection for more than 10 s.
    """
    if all(map(allowed, ("lan_direct", "other_direct", "private_relay", "public_relay"))):
        return True
    try:
        async with asyncio.timeout(within):
            while not _runs_on(conn, allowed):
                await asyncio.sleep(0.1)
    except TimeoutError:
        return False
    return True


async def lost(conn, allowed, pause=None):
    """Request a negotiated pause while control is allowed. Otherwise close."""
    # With no path at all it is between two of them: QUIC ends it if none follows.
    while not (now := _kinds(conn)) or any(map(allowed, now)) or conn.close_reason() is not None:
        await asyncio.sleep(0.1)
    if pause is not None:
        routes, wishes = pause
        if any(map(routes.control_on, now)):
            from .pause import Stop

            wishes.add(Stop("pause", reason="route_policy"))
            # The transfer's ordinary pause path takes over, until control may not stay either.
            while not (now := _kinds(conn)) or any(map(routes.control_on, now)) or conn.close_reason() is not None:
                await asyncio.sleep(0.1)
    conn.close(0, b"")
