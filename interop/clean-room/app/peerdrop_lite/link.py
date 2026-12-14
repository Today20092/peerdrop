"""Links (§10.1), fingerprints (§8.1) and labels (§4.1)."""

import base64
import ipaddress
import re
import struct
import unicodedata
from typing import NamedTuple
from urllib.parse import quote, unquote_to_bytes, urlsplit

from blake3 import blake3

from . import route

_LINK = re.compile(r"peerdrop://v2/([0-9a-f]{64})(?:\?([^#]*))?(?:#(.*))?", re.S)
_PORT = re.compile(r"[1-9][0-9]{0,4}")
_LABEL = re.compile(r"[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?")


class BadLink(ValueError):
    pass


class Link(NamedTuple):
    peer: str
    mode: str = "push"
    relays: tuple = ()
    addrs: tuple = ()
    hosts: tuple = ()
    token: str | None = None

    def __str__(self):
        out = [f"peerdrop://v2/{self.peer}?m={self.mode}"]
        for name, values in (("r", self.relays), ("a", self.addrs), ("h", self.hosts)):
            out += [f"&{name}={quote(v, safe='-._~:/')}" for v in values]
        return "".join(out) + (f"#{self.token}" if self.token else "")


def _need(good, why):
    if not good:
        raise BadLink(why)  # never with the link itself: it may hold a secret


def _decoded(value):
    _need(not re.search(r"%(?![0-9A-Fa-f]{2})", value), "a broken escape")
    try:
        return unquote_to_bytes(value).decode("utf-8")
    except UnicodeDecodeError:
        raise BadLink("a value that is not UTF-8") from None


def _port(text):
    _need(_PORT.fullmatch(text) and int(text) <= 65535, "a bad port")
    return text


def _addr(value):
    bare, _, port = value.rpartition(":")
    try:
        if bare.startswith("[") and bare.endswith("]"):
            _need("%" not in bare, "an IPv6 address with a zone")
            return f"[{ipaddress.IPv6Address(bare[1:-1])}]:{_port(port)}"
        return f"{ipaddress.IPv4Address(bare)}:{_port(port)}"
    except ipaddress.AddressValueError:
        raise BadLink("a bad address") from None


def _host(value):
    name, _, port = value.rpartition(":")
    labels = name.split(".")
    _need(len(name) <= 253 and all(_LABEL.fullmatch(part) for part in labels), "a bad host name")
    _need(labels[-1][0].isalpha(), "a host name that could be an address")
    return f"{name}:{_port(port)}"


def _relay(value):
    _need(value.startswith("https://") and all("!" <= c <= "~" for c in value), "a bad relay")
    try:
        parts = urlsplit(value)
        _need(parts.hostname and "@" not in parts.netloc and parts.port != 0, "a bad relay")
    except ValueError:
        raise BadLink("a bad relay") from None
    return value


def is_token(text) -> bool:
    if not re.fullmatch(r"pdt_[A-Za-z0-9_-]{43}", text):
        return False
    secret = base64.urlsafe_b64decode(text[4:] + "=")
    return base64.urlsafe_b64encode(secret).decode().rstrip("=") == text[4:]


def parse(text: str) -> Link:
    _need(all("!" <= c <= "~" for c in text), "a character that a link never has")
    found = _LINK.fullmatch(text)
    _need(found, "not a peerdrop://v2/ link")
    peer, query, token = found.groups()
    mode, lists = None, {"r": [], "a": [], "h": []}
    for part in (query or "").split("&"):
        name, _, value = part.partition("=")
        _need("%" not in name, "an escape in a name")
        value = _decoded(value)
        if name == "m":
            _need(mode is None, "two modes")
            _need(value in ("push", "pull"), "an unknown mode")
            mode = value
        elif name in lists:
            lists[name].append({"r": _relay, "a": _addr, "h": _host}[name](value))
    _need(token is None or is_token(token), "a broken token")
    return Link(peer, mode or "push", *(tuple(v) for v in lists.values()), token)


def hints(link: Link, policy: str, networks=None) -> tuple:
    """The relays, addresses and names that a peer with this policy and no list of its own may use."""
    public = policy in ("auto", "direct_only")
    addrs = [a for a in link.addrs if policy != "local_only" or route.is_local(a, networks)]
    return list(link.relays) if public else [], addrs, list(link.hosts) if public else []


def fingerprint(peer: str) -> str:
    stream = blake3(b"peerdrop/fingerprint/v2\0" + bytes.fromhex(peer))
    groups, at = [], 0
    while len(groups) < 3:
        (word,) = struct.unpack(">I", stream.digest(length=4, seek=at))
        at += 4
        if word < 4294960000:
            groups.append(f"{word % 10000:04}")
    return "-".join(groups)


KINDS = ("desktop", "phone", "tablet", "web", "cli", "service", "other")


def shown(sent: dict, most=64) -> dict:
    """What a peer says about itself, fit to show: no controls, nothing that turns text around, cut."""
    out = {}
    for name in ("app", "app_version", "device_name"):
        text = "".join(c for c in sent.get(name) or "" if unicodedata.category(c) not in ("Cc", "Cf", "Zl", "Zp"))
        out[name] = text[:most] or None
    kind = sent.get("device_kind")
    out["device_kind"] = None if kind is None else kind if kind in KINDS else "other"
    return out


def plain(text: str) -> str:
    """Any other text of a peer, such as a path, on one line of a terminal."""
    return "".join(c if unicodedata.category(c) not in ("Cc", "Cf", "Zl", "Zp") else "�" for c in text)
