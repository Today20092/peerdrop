"""Name the kind of route in a CLI reply's ``path``, so that a result can be published without addresses.

The name comes from the address range alone. It does not prove which interface or network carried the bytes:
a Tailscale subnet router or another VPN also uses private ranges, an exit node can carry a public one,
and a carrier can use the range that Tailscale uses. The CLI gives only the last path of a transfer.
"""

from ipaddress import IPv4Address, IPv6Address, ip_address, ip_network

_NETWORKS = {
    name: tuple(map(ip_network, networks))
    for name, networks in {
        "tailscale": ("100.64.0.0/10", "fd7a:115c:a1e0::/48"),
        "lan": ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "169.254.0.0/16", "fe80::/10"),
        "private": ("127.0.0.0/8", "::1/128", "fc00::/7"),
    }.items()
}
_GLOBAL_V6 = ip_network("2000::/3")


def classify_path(reply: dict) -> str:
    """One of ``public``, ``lan``, ``tailscale``, ``private``, ``relay``, ``mixed``, ``unknown``.

    ``mixed`` is a path that names both a direct address and a relay. Never returns any part of the input.
    """
    path = reply.get("path")
    if not isinstance(path, dict) or not path or not path.keys() <= {"direct", "relay"}:
        return "unknown"
    kinds = []
    if "direct" in path:
        kinds.append(_direct(path["direct"]))
    if "relay" in path:
        relay = path["relay"]
        kinds.append("relay" if isinstance(relay, str) and relay else "unknown")
    if "unknown" in kinds:
        return "unknown"
    return "mixed" if len(kinds) > 1 else kinds[0]


def _direct(text: object) -> str:
    """``text`` is an address with its port, as Rust writes it: ``1.2.3.4:5`` or ``[::1%2]:5``."""
    if not isinstance(text, str):
        return "unknown"
    host, _, port = text.rpartition(":")
    bracketed = host.startswith("[") and host.endswith("]")
    if not (port.isascii() and port.isdigit() and len(port) <= 5 and 0 < int(port) <= 65535):
        return "unknown"
    try:
        address = ip_address(host[1:-1] if bracketed else host)
    except ValueError:
        return "unknown"
    if bracketed != isinstance(address, IPv6Address):
        return "unknown"
    if isinstance(address, IPv6Address) and address.ipv4_mapped:
        address = address.ipv4_mapped
    # Tailscale comes first: its IPv6 range lies inside the private one.
    for name, networks in _NETWORKS.items():
        if any(address in network for network in networks):
            return name
    # By range, not only `is_global`: that also holds for some multicast and reserved addresses.
    unicast = not address.is_multicast and (
        not address.is_reserved if isinstance(address, IPv4Address) else address in _GLOBAL_V6
    )
    return "public" if unicast and address.is_global else "unknown"
