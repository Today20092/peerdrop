"""Experimental ways to connect without an iroh endpoint (docs/protocol/extensions/lan-bindings.md).

Each has an endpoint with the few calls that `Peer` uses, so the session above it stays the same.
Off unless a program makes such an endpoint itself.
"""

import asyncio
from contextlib import suppress
from urllib.parse import quote

from iroh import iroh_ffi as iroh

from ..v2.link import parse

HEAD_START = 0.25  # seconds that an address has before the next one is tried too
AT_ONCE = 8  # attempts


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


async def race(dial, addresses):
    """The first connection that `dial` makes. The other attempts end, and a second connection closes."""
    waiting, running = list(addresses), set()
    winner = None
    last = Gone("no address on the local network")
    try:
        while waiting or running:
            if waiting and len(running) < AT_ONCE:
                running.add(asyncio.create_task(dial(waiting.pop(0))))
            more = waiting and len(running) < AT_ONCE
            done, _ = await asyncio.wait(
                running, timeout=HEAD_START if more else None, return_when=asyncio.FIRST_COMPLETED
            )
            if done:
                running.remove(first := done.pop())
                try:
                    winner = first.result()
                    return winner
                except Gone as e:
                    last = e
                except OSError as e:
                    last = Gone(f"no connection: {type(e).__name__}")
        raise last
    finally:
        for task in running:
            task.cancel()
        try:
            await asyncio.gather(*running, return_exceptions=True)
        except asyncio.CancelledError:
            # The caller never received the winner.
            if winner is not None:
                winner.close(0)
            raise
        finally:
            for task in running:
                if not task.cancelled() and task.exception() is None:
                    task.result().close(0)
