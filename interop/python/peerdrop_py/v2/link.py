"""Links (§10.1): read, written in full or short enough for a QR code, and without the hints that a
route policy forbids."""

import asyncio
import ipaddress
import re
from dataclasses import dataclass, field, replace
from urllib.parse import quote, unquote

from .. import rules
from . import route

QR_BYTES = 250
LOOKUP = 5  # seconds the names of a link may take, as its other hints wait for them
MOST_NAMES = 8  # how many of them are looked up, so that no link causes a flood
CONTAINERS = [ipaddress.ip_network(n) for n in ("172.16.0.0/12", "100.64.0.0/10")]


@dataclass
class Link(rules.Link):
    """With names and ports (`h=`), which only a v2 link has."""

    hosts: list[str] = field(default_factory=list)


def parse(text: str) -> Link:
    match = re.fullmatch(r"peerdrop://v2/([0-9a-f]{64})(?:\?([^#]*))?(?:#(.*))?", text.strip())
    if not match:
        raise ValueError("not a PeerDrop v2 link")
    peer, query, token = match.groups()
    if token is not None:
        rules.token_secret(token)
    out, mode = Link(peer, "push", [], [], token), None
    for pair in filter(None, (query or "").split("&")):
        name, _, value = pair.partition("=")
        # Some readers would decode a name, and see another link.
        if "%" in name or re.search(r"%(?![0-9A-Fa-f]{2})", value):
            raise ValueError("broken escape in the link")
        value = unquote(value, errors="strict")
        if name == "m":
            if mode or value not in ("push", "pull"):
                raise ValueError("no one mode in the link")
            out.mode = mode = value
        elif name == "r":
            out.relays.append(_relay(value))
        elif name == "a":
            out.addrs.append(_address(value))
        elif name == "h":
            out.hosts.append(_host(value))
    return out


def write(link: rules.Link) -> str:
    """The full link, secret included. It leaves out a hint that no reader takes, such as an
    address that only means something on this device."""
    query = [f"m={link.mode}"]
    hosts = getattr(link, "hosts", [])  # one that came as a v1 link has none
    for name, check, values in (("r", _relay, link.relays), ("a", _address, link.addrs), ("h", _host, hosts)):  # fmt: skip
        for value in values:
            try:
                query.append(f"{name}={quote(check(value), safe=':/')}")
            except ValueError:
                pass
    return f"peerdrop://v2/{link.peer}?{'&'.join(query)}" + (f"#{link.token}" if link.token else "")


def qr(link: rules.Link) -> str | None:
    """The link for a QR code, at most `QR_BYTES` long, secret included: one relay and the best one
    or two addresses or names. None if not even one of each fits: show `write` as text, or save it
    to a file."""
    full = parse(write(link))  # only hints that get into the text count
    short = replace(full, relays=[], addrs=[], hosts=[])
    direct = iter(_best_first(full))

    def add(hints):
        for kind, value in hints:
            getattr(short, kind).append(value)
            if len(write(short)) <= QR_BYTES:
                return True
            getattr(short, kind).pop()
        return False

    reachable = add(direct) or not full.addrs + full.hosts
    relayed = add(("relays", r) for r in full.relays) or not full.relays
    add(direct)
    return write(short) if reachable and relayed else None


def _best_first(link):
    """The best way from outside and the best on the same network come first."""
    ranked = [(0, ("hosts", h)) for h in link.hosts] + [(_rank(a), ("addrs", a)) for a in link.addrs]
    by_rank = [[hint for r, hint in ranked if r == rank] for rank in range(4)]
    # Public and private ones take turns.
    turns = [(i, rank, hint) for rank in (0, 1) for i, hint in enumerate(by_rank[rank])]
    first = [hint for _, _, hint in sorted(turns, key=lambda turn: turn[:2])]
    return first + by_rank[2] + by_rank[3]


def _rank(address) -> int:
    """0: public. 1: private. 2: private, but often of a container or a VPN. 3: of no use on
    another device."""
    ip = ipaddress.ip_address(address.rpartition(":")[0].strip("[]"))
    ip = getattr(ip, "ipv4_mapped", None) or ip
    if ip.is_loopback or ip.is_link_local or ip.is_unspecified:
        return 3
    if any(ip in network for network in CONTAINERS):
        return 2
    return int(route.kind(address, True) == "lan_direct")


def allowed(link: rules.Link, routes: route.Permissions) -> Link:
    """The link with only the hints this peer may use. It has to come before a name is looked up and
    before dialling (§5.1)."""
    return Link(
        link.peer, link.mode,
        [r for r in link.relays if routes.control_on(route.kind(r, False))],
        [a for a in link.addrs if routes.control_on(route.kind(a, True))],
        link.token,
        # The system's DNS is on nobody's list of private lookup services.
        list(getattr(link, "hosts", [])) if "public" in routes.public_lookup else [],
    )  # fmt: skip


async def reachable(link: rules.Link, routes: route.Permissions) -> Link:
    """`allowed`, with the addresses behind its names."""
    link = allowed(link, routes)
    found = await asyncio.gather(*map(_look_up, link.hosts[:MOST_NAMES]))
    return allowed(replace(link, addrs=link.addrs + sum(found, [])), routes)


async def _look_up(host) -> list[str]:
    name, _, port = host.rpartition(":")
    try:
        async with asyncio.timeout(LOOKUP):
            found = await asyncio.get_running_loop().getaddrinfo(name, int(port))
    except (OSError, TimeoutError):
        return []
    ips = dict.fromkeys(str(address[0]) for *_, address in found)
    return [f"[{ip}]:{port}" if ":" in ip else f"{ip}:{port}" for ip in ips]


def _relay(value):
    if not re.fullmatch(r"https://[A-Za-z0-9.:\[\]-]+(/[!-~]*)?", value):
        raise ValueError("bad relay in the link")
    return value


def _port(text):
    if not re.fullmatch(r"[1-9][0-9]{0,4}", text) or int(text) > 65535:
        raise ValueError("bad port in the link")


def _address(value) -> str:
    ip, _, port = value.rpartition(":")
    _port(port)
    if "%" in ip:  # a zone names an interface of one device
        raise ValueError("bad address in the link")
    if ip.startswith("[") and ip.endswith("]"):
        return f"[{ipaddress.IPv6Address(ip[1:-1])}]:{port}"
    return f"{ipaddress.IPv4Address(ip)}:{port}"


def _host(value) -> str:
    name, _, port = value.rpartition(":")
    _port(port)
    label = r"(?!-)[A-Za-z0-9-]{1,63}(?<!-)"
    # A last label that starts with a digit may be a number, so an address.
    if len(name) > 253 or not re.fullmatch(rf"({label}\.)*(?=[A-Za-z]){label}", name):
        raise ValueError("bad host in the link")
    return value
