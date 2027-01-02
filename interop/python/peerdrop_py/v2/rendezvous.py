"""Meeting by code across networks (§11.12), `x-rendezvous`: what both sides work out and check.

An experiment without an outside review, off unless a person turns it on. Nothing here opens a
connection.
"""

import ipaddress
import re
from dataclasses import replace

from blake3 import blake3

from . import link as links
from . import route
from .frames import Malformed, fields, parse

PATH = ".well-known/peerdrop/rendezvous"
MAX_BYTES = 1024  # of a request and of an answer
MAX_HINT = 512
BUCKET = 600  # seconds, and the longest that a hint is held
SKEW = 120  # seconds that two clocks may differ
PLACES = 5  # volunteers that a caller asks for one bucket
NAMES = 15  # the most names that are looked up for them

_NOT_PUBLIC = [
    ipaddress.ip_network(n)
    for n in (
        "0.0.0.0/8", "10.0.0.0/8", "100.64.0.0/10", "127.0.0.0/8", "169.254.0.0/16", "172.16.0.0/12",
        "192.0.0.0/24", "192.0.2.0/24", "192.168.0.0/16", "198.18.0.0/15", "198.51.100.0/24",
        "203.0.113.0/24", "224.0.0.0/3", "2001::/23", "2001:db8::/32", "2002::/16", "3fff::/20",
    )
]  # fmt: skip
_GIVEN = ipaddress.ip_network("2000::/3")
_RELAY = re.compile(r"https://([^/:]+?)\.?(?::([0-9]+))?/?")
_DIRECTORY = re.compile(r"https://(?:\[([0-9A-Fa-f:.]+)\]|([A-Za-z0-9.-]+))(?::([0-9]+))?/?")


def _lp(text: str) -> bytes:
    return len(text).to_bytes(2, "big") + text.encode()


def public(address: str) -> bool:
    ip = ipaddress.ip_address(address)
    return (ip.version == 4 or ip in _GIVEN) and not any(ip in network for network in _NOT_PUBLIC)


def ranking(keys, locator: str, bucket: int) -> list[str]:
    """The volunteers for a locator, by their keys in hex, the first to ask first."""
    before = b"peerdrop/hrw/v1\0" + _lp("public") + _lp(locator) + bucket.to_bytes(8, "big")
    return sorted(sorted(keys), key=lambda key: blake3(before + bytes.fromhex(key)).digest(), reverse=True)


def buckets(now: float) -> list[int]:
    """Those that a caller asks, as its clock and the other one may differ."""
    bucket, second = divmod(int(now), BUCKET)
    more = [bucket - 2] if second < SKEW else [bucket + 1] if second >= BUCKET - SKEW else []
    return [bucket, bucket - 1, *more]


def _networks(addresses) -> set:
    ips = map(ipaddress.ip_address, addresses)
    return {ipaddress.ip_network((ip, 24 if ip.version == 4 else 48), strict=False) for ip in ips}


def holders_first(places: list, relays: list) -> list:
    """The order in which a listener registers, as numbers of its places: those in the network of a relay of
    its hint come last. `places` holds the addresses of each. This peer has no relay, so it never needs it."""
    return sorted(range(len(places)), key=lambda n: bool(_networks(places[n]) & _networks(relays)))


def enough(valid: int, held: int) -> bool:
    """Whether `held` volunteers are enough for a listener whose merged list has `valid` ones."""
    return held >= (1 if valid < 3 else 2)


def takes_place(addresses, networks: set, is_public=public) -> list[str]:
    """Where a volunteer at `addresses` is reached, or nothing if it gets no place beside those in `networks`.
    It counts with one network of each family, that of its smallest address, and adds those."""
    if not addresses or not all(map(is_public, addresses)):
        return []
    ips = [ipaddress.ip_address(address) for address in addresses]
    own = _networks(min(of) for version in (4, 6) if (of := [ip for ip in ips if ip.version == version]))
    if own & networks:
        return []
    networks |= own
    return [address for address in addresses if _networks([address]) <= own]


def write_hint(peer: str, relays, addrs, is_public=public) -> str:
    """The hint for as many of the public ways to `peer` as fit. Raises `ValueError` if there is none."""
    link = links.Link(peer, "push", [], [], None)
    for held, ways in ((link.relays, relays), (link.addrs, addrs)):
        for way in ways:
            held.append(way)
            try:
                read_hint(links.write(link), is_public)
            except ValueError:
                held.pop()
    if not link.relays + link.addrs:
        raise ValueError("this device has no relay and no public address that a volunteer may show")
    return links.write(link)


def read_hint(text: str, is_public=public) -> links.Link:
    """The hint as a link, or `ValueError`. Whoever uses it still looks where the names of its relays
    lead: `relay_name`."""
    names = [pair.partition("=")[0] for pair in text.partition("?")[2].split("&")]
    if len(text) > MAX_HINT or not re.fullmatch('[!"$-~]*', text) or not {"m"} <= set(names) <= {"m", "r", "a"}:
        raise ValueError("not a hint")
    link = links.parse(text)
    if link.mode != "push" or not link.relays + link.addrs or len(link.relays) > 2:
        raise ValueError("not a hint")
    for relay in link.relays:
        relay_name(relay)
    if not all(is_public(address.rpartition(":")[0].strip("[]")) for address in link.addrs):
        raise ValueError("the hint holds an address that is not public")
    return link


def relay_name(url: str) -> tuple[str, int]:
    """The name and port of a relay in a hint."""
    found = _RELAY.fullmatch(url)
    if not found:
        raise ValueError("bad relay in the hint")
    links._host(f"{found[1]}:{found[2] or 443}")
    return found[1], int(found[2] or 443)


def directory_address(text: str) -> tuple[str, int]:
    """The host and port of the directory of a group. Raises `ValueError`, without the text: a person may
    have put a secret in it."""
    found = _DIRECTORY.fullmatch(text)
    if not found:
        raise ValueError("bad address of a directory")
    six, host, port = found[1], found[2], found[3] or "443"
    if six or re.fullmatch(r"[0-9.]+", host):
        links._port(port)
        try:
            address = ipaddress.IPv6Address(six) if six else ipaddress.IPv4Address(host)
        except ipaddress.AddressValueError:
            raise ValueError("bad address of a directory") from None
        return str(address), int(port)
    links._host(f"{host}:{port}")
    return host, int(port)


def is_address(host: str) -> bool:
    try:
        ipaddress.ip_address(host)
    except ValueError:
        return False
    return True


def asks_volunteers(policy: str) -> bool:
    return "public" in route.POLICIES[policy].public_lookup


def asks_directory(policy: str, host: str, dns: bool) -> bool:
    """Whether the policy lets this peer ask a directory at `host`. `dns`: a DNS server is on its own list."""
    lookup = route.POLICIES[policy].public_lookup
    return "public" in lookup or ("private" in lookup and (dns or is_address(host)))


def usable(link: links.Link, policy: str, relays: bool, own, dns: bool) -> links.Link:
    """The hint of a directory without the relays that this peer may not use. `relays`: it has any at all."""
    allowed = route.POLICIES[policy].signaling_relay if relays and policy != "direct_only" else ()
    if "public" in allowed:
        return link
    mine = {relay_name(url) for url in own} if "private" in allowed and dns else set()
    return replace(link, relays=[url for url in link.relays if relay_name(url) in mine])


def _seconds(v):
    if not isinstance(v, int) or isinstance(v, bool) or not 0 <= v <= BUCKET:
        raise Malformed("bad seconds")
    return v


def _text(form, most):
    def check(v):
        if not isinstance(v, str) or len(v) > most or not re.fullmatch(form, v):
            raise Malformed("bad text")
        return v

    return check


_TYPE = _text(".+", 64)
_ANSWERS = {
    "x-rendezvous_held": fields({"type": _TYPE, "seconds": _seconds}),
    "x-rendezvous_hint": fields(
        {"type": _TYPE, "hint": _text('peerdrop://v2/[!"$-~]*', MAX_HINT), "seconds": _seconds}
    ),
    "x-rendezvous_refused": fields({"type": _TYPE, "reason": _text("[a-z0-9_-]+", 64)}),
}


def answer(raw: bytes) -> dict:
    """What a volunteer said. Raises `Malformed`."""
    message = parse(raw)
    kind = message.get("type")
    if not isinstance(kind, str) or kind not in _ANSWERS:
        raise Malformed("not an answer")
    return _ANSWERS[kind](message)
