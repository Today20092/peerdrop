"""Experimental ways to connect without an iroh endpoint (docs/protocol/extensions/lan-bindings.md).

Each has an endpoint with the few calls that `Peer` uses, so the session above it stays the same.
Off unless a program makes such an endpoint itself.
"""

from contextlib import suppress
from urllib.parse import quote

from iroh import iroh_ffi as iroh

from ..v2.link import parse


class Gone(iroh.IrohError):
    """A stream or a connection ended. The session above catches iroh's error, and so this one."""

    def __init__(self, what=""):
        Exception.__init__(self, what)

    def __str__(self):
        return Exception.__str__(self)


def with_hints(link: str, name: str, addresses) -> str:
    """The link, that also says where a binding listens. `name` is its parameter, `x-lan-tcp`."""
    link, mark, token = link.partition("#")
    return link + "".join(f"&{name}={quote(a, safe=':')}" for a in addresses) + mark + token


def hints(link: str, name: str) -> list[str]:
    """Where the peer behind this link listens with that binding. Hints that nobody can dial are left out."""
    found = []
    for pair in link.partition("#")[0].partition("?")[2].split("&"):
        if pair.partition("=")[0] == name:
            with suppress(ValueError):
                found += parse(f"peerdrop://v2/{'0' * 64}?a={pair.partition('=')[2]}").addrs
    return found
