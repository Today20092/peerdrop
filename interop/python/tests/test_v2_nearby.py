"""Who is on this network (§9.1)."""

import asyncio
import sys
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


@pytest.mark.skipif(
    all(str(ip.ip).startswith("127.") for a in ifaddr.get_adapters() for ip in a.ips if ip.is_IPv4),
    reason="this PC is on no network",
)
def test_an_offer_whose_local_path_only_flashes_is_not_refused(tmp_path, monkeypatch):
    """iroh keeps the loopback path and closes the others at once. Here only those count as local."""

    seen = []

    class Watch(peer_module.PathWatch):
        async def on_event(self, event):
            seen.append(getattr(event, "remote_addr", "missed some"))
            await super().on_event(event)

    def kind(address, is_ip):
        return "other_direct" if address.startswith("127.") else "lan_direct"

    async def yes(_):
        return True

    async def go():
        monkeypatch.setattr(route, "kind", kind)
        monkeypatch.setattr(peer_module, "PathWatch", Watch)
        receiver, sender = await Peer.open(tmp_path / "a", True), await Peer.open(tmp_path / "b")
        receiver.inbox, receiver.ask = tmp_path / "in", yes
        serving = asyncio.create_task(receiver.serve())
        out = await send.push(sender, without_a_token(receiver), text="hi")
        # The Macs of GitHub often open no second path, so there is nothing to count.
        only_loopback = all(path.startswith("127.") for path in seen)
        if sys.platform == "darwin" and out.get("declined") and only_loopback:
            pytest.skip(f"iroh opened no local path here: {seen}")
        assert out["items"][0]["status"] == "saved", (out, seen)
        assert out.get("declined") is None
        serving.cancel()
        await asyncio.gather(serving, *receiver.serving, return_exceptions=True)
        await receiver.endpoint.close()
        await sender.endpoint.close()

    run(go())
