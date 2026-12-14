"""Route policies (§5), and which addresses are on the local network (§9.1).

This peer has no relay and no lookup service. Every path that it can have is direct."""

import ipaddress
import socket
import sys
import time

import psutil

BOTH = ["public", "private"]
POLICIES = {
    "auto": {"public_lookup": BOTH, "signaling_relay": BOTH, "direct_paths": "any", "payload_relay": BOTH},
    "direct_only": {"public_lookup": BOTH, "signaling_relay": BOTH, "direct_paths": "any", "payload_relay": []},
    "local_only": {"public_lookup": [], "signaling_relay": [], "direct_paths": "lan", "payload_relay": []},
    "private_only": {
        "public_lookup": ["private"], "signaling_relay": ["private"], "direct_paths": "any", "payload_relay": ["private"],
    },
}  # fmt: skip
PRIVATE = [ipaddress.ip_network(n) for n in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "fc00::/7")]
OVERLAY = [ipaddress.ip_network(n) for n in ("100.64.0.0/10", "fd7a:115c:a1e0::/48")]  # VPNs (§9.1)


def both(one: str, other: str) -> dict:
    """What a session of two peers with these policies allows."""
    a, b = POLICIES[one], POLICIES[other]
    out = {k: [v for v in a[k] if v in b[k]] for k in ("public_lookup", "signaling_relay", "payload_relay")}
    out["direct_paths"] = "lan" if "lan" in (a["direct_paths"], b["direct_paths"]) else "any"

    def on(relays):
        return {
            "lan_direct": True, "other_direct": out["direct_paths"] == "any",
            "private_relay": "private" in relays, "public_relay": "public" in relays,
        }  # fmt: skip

    return {"permissions": out, "control_on": on(out["signaling_relay"]), "payload_on": on(out["payload_relay"])}


def _tunnels() -> set:
    """The names of interfaces that are a VPN or a tunnel."""
    if sys.platform != "win32":
        return {n for n, s in psutil.net_if_stats().items() if "pointopoint" in getattr(s, "flags", "").split(",")}
    import ctypes as c
    from ctypes import wintypes as w

    class Adapter(c.Structure):
        pass

    Adapter._fields_ = [
        ("length", w.ULONG), ("index", w.DWORD), ("next", c.POINTER(Adapter)), ("name", c.c_char_p),
        ("unicast", c.c_void_p), ("anycast", c.c_void_p), ("multicast", c.c_void_p), ("dns", c.c_void_p),
        ("suffix", c.c_wchar_p), ("description", c.c_wchar_p), ("friendly", c.c_wchar_p),
        ("physical", c.c_ubyte * 8), ("physical_length", w.ULONG), ("flags", w.ULONG), ("mtu", w.ULONG),
        ("type", w.DWORD),
    ]  # fmt: skip
    ask = c.WinDLL("iphlpapi").GetAdaptersAddresses
    size = w.ULONG(32768)
    for _ in range(4):
        room = c.create_string_buffer(size.value)
        code = ask(0, 0xE, None, room, c.byref(size))  # 0xE: no anycast, multicast or DNS servers
        if code != 111:  # ERROR_BUFFER_OVERFLOW: `size` now says how much it takes
            break
    if code == 232:  # no adapter at all
        return set()
    if code:
        raise OSError(code, "GetAdaptersAddresses")
    out, one = set(), c.cast(room, c.POINTER(Adapter))
    while one:
        if one.contents.type in (23, 53, 131):  # PPP, proprietary virtual, tunnel
            out.add(one.contents.friendly)
        one = one.contents.next
    return out


_seen = (0.0, [])


def networks() -> list:
    """The networks that this device is attached to, without VPNs and tunnels."""
    global _seen
    if time.monotonic() - _seen[0] < 0.1:
        return _seen[1]
    out, tunnels, stats = [], _tunnels(), psutil.net_if_stats()
    for name, addresses in psutil.net_if_addrs().items():
        if name in tunnels or (name in stats and not stats[name].isup):
            continue
        for a in addresses:
            if a.family in (socket.AF_INET, socket.AF_INET6):
                # psutil gives no mask for IPv6 on Windows. 64 is that of every ordinary network.
                bits = a.netmask or ("64" if a.family == socket.AF_INET6 else "32")
                if a.family == socket.AF_INET6 and ":" in bits:
                    bits = str(bin(int(ipaddress.IPv6Address(bits))).count("1"))
                out.append(ipaddress.ip_network(f"{a.address.split('%')[0]}/{bits}", strict=False))
    _seen = (time.monotonic(), out)
    return out


def ip_of(address: str):
    """The IP address in `ip:port`, or None if it is none, such as that of a relay."""
    try:
        ip = ipaddress.ip_address(address.rpartition(":")[0].strip("[]").split("%")[0])
    except ValueError:
        return None
    return getattr(ip, "ipv4_mapped", None) or ip


def is_local(address: str, attached=None) -> bool:
    ip = ip_of(address)
    if ip is None:
        return False
    if ip.is_loopback:
        return True
    if any(ip in n for n in OVERLAY) or not (ip.is_link_local or any(ip in n for n in PRIVATE)):
        return False
    return any(ip in n for n in (networks() if attached is None else attached))
