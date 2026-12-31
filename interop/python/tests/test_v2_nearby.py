"""Who is on this network (§9.1)."""

import asyncio
from types import SimpleNamespace
from typing import Any

import ifaddr
import pytest
from iroh import iroh_ffi as iroh
from peerdrop_py import peer as peer_module
from peerdrop_py.peer import Peer
from peerdrop_py.v2 import route, send
from test_peer import run
from test_v2_code import without_a_token


class Conn:
    """A connection that stays on the path of a VPN."""

    callback: Any

    def paths(self):
        return [SimpleNamespace(remote_addr="100.64.0.7:1", is_ip=True)]

    def watch_path_events(self, callback):
        self.callback = callback


def test_iroh_can_drop_a_path_callback_from_a_worker_thread(tmp_path, monkeypatch):
    """Exercise both calls the binding makes on the registered fallback loop."""
    registered = []
    setter = iroh.uniffi_set_default_event_loop

    def register(loop):
        registered.append(loop)
        setter(loop)

    async def go():
        peer = await Peer.open(tmp_path)
        try:
            (fallback,) = registered
            started, ended = asyncio.Event(), asyncio.Event()

            async def callback():
                started.set()
                try:
                    await asyncio.Future()
                finally:
                    ended.set()

            job = await asyncio.to_thread(asyncio.run_coroutine_threadsafe, callback(), fallback)
            await asyncio.wait_for(started.wait(), 3)
            await asyncio.to_thread(fallback.call_soon, job.cancel)
            await asyncio.wait_for(ended.wait(), 3)
            assert job.cancelled()
        finally:
            await peer.endpoint.close()

    monkeypatch.setattr(iroh, "uniffi_set_default_event_loop", register)
    asyncio.run(go(), debug=True)


def test_a_local_path_that_closed_at_once_still_counts(tmp_path, monkeypatch):
    """For its connection, and for 6 s for the next ones of that peer. Nobody else gains by it."""

    async def go():
        peer = await Peer.open(tmp_path / "a", True)
        first, next_, other = Conn(), Conn(), Conn()
        peer._watch(first, "them")
        peer._watch(other, "another")
        assert not await peer.open_to("them", first, 0)
        await first.callback.on_event(iroh.PathEvent.OPENED("1", "192.168.1.2:1", ""))
        for elsewhere in ("https://relay.example/", "100.64.0.8:1"):
            await other.callback.on_event(iroh.PathEvent.OPENED("1", elsewhere, ""))
        assert await peer.open_to("them", first, 0)
        assert await peer.open_to("them", next_, 0)
        assert not await peer.open_to("another", other, 0)
        monkeypatch.setattr(peer_module, "LOCAL_PATH", 0)  # as if the 6 s were over
        assert await peer.open_to("them", first, 0)
        assert not await peer.open_to("them", next_, 0)
        await peer.endpoint.close()

    run(go())


def test_a_local_path_that_closes_before_the_watch_starts_still_counts(tmp_path, monkeypatch):
    async def go():
        peer = await Peer.open(tmp_path)
        conn: Any = Conn()
        vpn = conn.paths()
        conn.paths = lambda: [*vpn, SimpleNamespace(remote_addr="192.168.1.9:1", is_ip=True)]
        peer._watch(conn, "them")
        conn.paths = lambda: vpn  # closed, and no event told of it
        assert await peer.open_to("them", conn, 0)
        await peer.endpoint.close()

    run(go())


@pytest.mark.skipif(
    all(str(ip.ip).startswith("127.") for a in ifaddr.get_adapters() for ip in a.ips if ip.is_IPv4),
    reason="this PC is on no network",
)
def test_an_offer_whose_local_path_only_flashes_is_not_refused(tmp_path, monkeypatch):
    """iroh keeps the loopback path and closes the others at once. Here only those count as local."""

    def kind(address, is_ip):
        return "other_direct" if address.startswith("127.") else "lan_direct"

    async def yes(_):
        return True

    # The path that flashes needs an address of the network: iroh opens one path between two peers on loopback.
    monkeypatch.undo()  # `loopback_only`

    async def offer(home):
        receiver, sender = await Peer.open(home / "a", True), await Peer.open(home / "b")
        receiver.inbox, receiver.ask = home / "in", yes
        serving = asyncio.create_task(receiver.serve())
        out = await send.push(sender, without_a_token(receiver), text="hi")
        serving.cancel()
        await asyncio.gather(serving, *receiver.serving, return_exceptions=True)
        await receiver.endpoint.close()
        await sender.endpoint.close()
        return out

    async def go():
        monkeypatch.setattr(route, "kind", kind)
        monkeypatch.setattr(peer_module, "LOCAL_PATH", 1)  # a refusal need not take 6 s
        # The path can close before `Peer._watch` runs. On a busy Mac that hit half of the first
        # offers, and up to 4 in a row. So one of ten has to get through. Without the watch, none does.
        for n in range(10):
            out = await offer(tmp_path / str(n))
            if out["items"][0]["status"] == "saved":
                break
        assert out["items"][0]["status"] == "saved", out
        assert out.get("declined") is None

    run(go())
