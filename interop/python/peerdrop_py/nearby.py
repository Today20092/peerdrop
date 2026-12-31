"""Finding the peer behind a code on the local network, with mDNS (v2 §10.2, §11.2)."""

import asyncio
import base64
import ipaddress
import re
import secrets
from collections.abc import Sequence
from contextlib import asynccontextmanager

from zeroconf import ServiceInfo
from zeroconf.asyncio import AsyncServiceBrowser, AsyncServiceInfo, AsyncZeroconf

from . import rules
from .rules import Lost
from .v2 import route

SERVICE = "_peerdrop._udp.local."
OTHERS = 2  # seconds to look for a second peer in the same slot


def _name(peer_id: str) -> str:
    return base64.b32encode(bytes.fromhex(peer_id)).decode().rstrip("=").lower()


def _peer_id(name: str) -> str | None:
    try:
        key = base64.b32decode(name.removesuffix("." + SERVICE).upper() + "====")
    except ValueError:
        return None
    return key.hex() if len(key) == 32 else None


def tcp_port(details: Sequence[str]) -> int | None:
    """Where a peer listens with `lan-tcp`, as its record says (lan-bindings.md, section 5)."""
    port = next((d[10:] for d in details if d.startswith("x-lan-tcp=")), "")
    return int(port) if re.fullmatch(r"[1-9][0-9]{0,4}", port) and int(port) < 65536 else None


def _local(addrs):
    """The local addresses, if there are any: a VPN's may answer first."""
    local = [a for a in addrs if route.kind(a, True) == "lan_direct"]
    return local or list(addrs)


@asynccontextmanager
async def showing(peer, slot: int):
    """Shows everyone on this network that `peer` has a code in `slot`."""
    addrs = [a.rpartition(":") for a in _local(peer.endpoint.addr().direct_addresses())]
    ips = {ipaddress.ip_address(host.strip("[]")) for host, _, _ in addrs}
    # shortcut: one port for all, which is what `Peer` binds; mDNS gives a name only one.
    port = int(peer.endpoint.bound_sockets()[0].rpartition(":")[2])
    name = _name(peer.id)
    details = f"v=2 rev={secrets.token_hex(4)} slot={slot}"
    info = ServiceInfo(
        SERVICE, f"{name}.{SERVICE}", port, properties={"user-data": details},
        server=f"{name}.local.", addresses=[ip.packed for ip in ips if ip.version == 4],
    )  # fmt: skip
    async with AsyncZeroconf() as zeroconf:
        await (await zeroconf.async_register_service(info))
        yield
        await (await zeroconf.async_unregister_service(info))


async def slots(me: str, within: float, wanted: int | None = None, lan_tcp=False) -> dict[str, tuple]:
    """The peers here that show a code: id -> (slot, link). With `wanted`, it ends soon after the
    first peer in that slot. With `lan_tcp`, the links hold where the peers listen with that binding,
    and no address if they do not. To save such a link, use `bindings.with_hints`: `a=` is for iroh."""
    found, first, asking = {}, asyncio.Event(), set()

    async def look(zeroconf, service, name):
        info = AsyncServiceInfo(service, name)
        if not await info.async_request(zeroconf, 3000):
            return
        details = (info.decoded_properties.get("user-data") or "").split(" ")
        slot = next((d[5:] for d in details if d.startswith("slot=")), "")
        peer_id = _peer_id(name)
        if not peer_id or peer_id == me or not (slot.isascii() and slot.isdigit()):
            return
        port = info.port
        if lan_tcp:
            port = tcp_port(details)
        ips = info.parsed_addresses() if port else []
        addrs = [f"[{a}]:{port}" if ":" in a else f"{a}:{port}" for a in ips]
        found[peer_id] = int(slot), rules.Link(peer_id, "push", [], _local(addrs), None)
        if int(slot) == wanted:
            first.set()

    def changed(zeroconf, service_type, name, state_change):
        task = asyncio.ensure_future(look(zeroconf, service_type, name))
        asking.add(task)
        task.add_done_callback(asking.discard)

    async with AsyncZeroconf() as zeroconf:
        browser = AsyncServiceBrowser(zeroconf.zeroconf, SERVICE, handlers=[changed])
        try:
            async with asyncio.timeout(within):
                await first.wait()
            await asyncio.sleep(OTHERS)
        except TimeoutError:
            pass
        finally:
            await browser.async_cancel()
            for task in asking:
                task.cancel()
    return found


async def find_slot(me: str, slot: int, within: float = 30, lan_tcp=False):
    """The link of the one peer here that shows a code in `slot`. If two do, one of them may be
    after the code, so it is neither."""
    here = [link for shown, link in (await slots(me, within, slot, lan_tcp)).values() if shown == slot]
    if not here:
        raise Lost("nobody here shows a code with this number")
    if len(here) > 1:
        raise ValueError("two devices show a code with this number; make a new code")
    return here[0]
