"""Strangers can't take every place for connections (§9.1)."""

import asyncio
import os
from contextlib import asynccontextmanager
from dataclasses import replace

import pytest
from peerdrop_py.peer import Peer
from peerdrop_py.v2 import frames, places
from peerdrop_py.v2.places import Places
from peerdrop_py.v2.room import address_in
from peerdrop_py.v2.send import push
from test_peer import run
from test_v2_grant_limits import invitation
from test_v2_pair import Device, until

MOST = 3


@pytest.fixture(autouse=True)
def few(monkeypatch):
    monkeypatch.setattr(places, "HANDSHAKES", MOST)
    monkeypatch.setattr(places, "CONNECTIONS", MOST)
    monkeypatch.setattr(places, "OF_ONE_PEER", 2)


class Crowd:
    """Connections by name, each from `ip:port`, and who was ended."""

    def __init__(self):
        self.places, self.ended = Places(), []

    def arrives(self, name, addr):
        self.places.arrives(name, address_in(addr), lambda: self.ended.append(name))

    def connects(self, name, addr="192.0.2.1:1", peer=None, known=False):
        self.arrives(name, addr)
        return self.places.connects(name, peer or name, known)


@pytest.mark.parametrize("stage", ["arrives", "connects"])
@pytest.mark.parametrize(
    "came, ended",
    [
        # The address with the most, though another one was there first.
        ({"a": "192.0.2.1:1", "b": "192.0.2.2:1", "c": "192.0.2.2:2", "d": "192.0.2.3:1"}, "b"),
        # The newcomer counts too.
        ({"a": "192.0.2.1:1", "b": "192.0.2.2:1", "c": "192.0.2.3:1", "d": "192.0.2.2:2"}, "b"),
        # All the same: the oldest.
        ({"a": "192.0.2.1:1", "b": "192.0.2.2:1", "c": "192.0.2.3:1", "d": "192.0.2.4:1"}, "a"),
        # One network may give a device as many addresses as it likes.
        ({"a": "192.0.2.1:1", "b": "[2001:db8::1]:1", "c": "[2001:db8::2:0:0:2]:1", "d": "192.0.2.2:1"}, "b"),
        ({"a": "[2001:db8:0:1::1]:1", "b": "[2001:db8::1]:1", "c": "192.0.2.1:1", "d": "[2001:db8::2]:1"}, "b"),
    ],
)
def test_the_oldest_of_the_address_with_the_most_leaves(stage, came, ended):
    crowd = Crowd()
    for name, addr in came.items():
        getattr(crowd, stage)(name, addr)
    assert crowd.ended == [ended]


def test_who_is_known_never_makes_room():
    crowd = Crowd()
    assert crowd.connects("paired", known=True) and crowd.connects("token") and crowd.connects("stranger")
    crowd.places.knows("token")
    assert crowd.connects("other", known=True) and crowd.ended == ["stranger"]
    # Nobody is left to make room, so no stranger gets in, and no more peers that are known either.
    assert not crowd.connects("late") and not crowd.connects("another", known=True)
    assert crowd.ended == ["stranger", "late", "another"]
    crowd.places.leaves("paired")
    assert crowd.connects("another", known=True)


def test_a_handshake_takes_no_place_of_a_connection():
    crowd = Crowd()
    for name in "abc":
        assert crowd.connects(name)
    for name in "def":
        crowd.arrives(name, "192.0.2.1:1")
    assert not crowd.ended


def test_one_peer_has_a_part_of_the_places():
    crowd = Crowd()
    assert [crowd.connects(n, peer="one", known=True) for n in "abc"] == [True, True, False]
    assert crowd.connects("d", peer="two", known=True) and not crowd.ended


@asynccontextmanager
async def devices(tmp_path, *names):
    made = [await Device(n, tmp_path / n).start() for n in ("host", *names)]
    try:
        yield made
    finally:
        for device in reversed(made):
            await device.stop()


@asynccontextmanager
async def strangers(tmp_path, link, count=MOST):
    """Connections that say nothing."""
    peers = [await Peer.open(tmp_path / f"stranger-{n}") for n in range(count)]
    try:
        yield [await peer._connect(link, frames.ALPN) for peer in peers]
    finally:
        for peer in peers:
            await peer.endpoint.close()


def gone(conns):
    return [conn.close_reason() is not None for conn in conns]


def source(tmp_path):
    file = tmp_path / "a.bin"
    file.write_bytes(b"x" * 1_000_000)
    return file


@pytest.mark.parametrize("by", ["pairing", "token"])
def test_a_device_gets_in_while_strangers_hold_every_place(tmp_path, by):
    async def go():
        async with devices(tmp_path, "guest") as (host, guest):
            if by == "pairing":
                host.peer.trust.pin(guest.peer.id, [], "guest")
            link = host.link if by == "pairing" else invitation(host)
            async with strangers(tmp_path, host.link) as conns:
                await until(lambda: len(host.peer._places._strangers) == MOST)
                out = await push(guest.peer, link, [source(tmp_path)])
                assert [i["status"] for i in out["items"]] == ["saved"]
                assert gone(conns) == [True, False, False]

    run(go())


@pytest.mark.parametrize("by", ["pairing", "token", "yes"])  # a pairing already while the person is asked
def test_strangers_do_not_end_a_transfer_that_runs(tmp_path, by):
    async def go():
        async with devices(tmp_path, "guest") as (host, guest):
            if by == "pairing":
                host.peer.trust.pin(guest.peer.id, [], "guest")
            host.peer.contacts_only = by != "yes"
            guest.peer.attempts, decided = 1, asyncio.Event()

            async def ask(offer):
                host.asked.append(offer)
                return by != "pairing" or await decided.wait()

            host.peer.ask = ask
            link = invitation(host) if by == "token" else host.link
            reader, writer = os.pipe()
            with open(reader, "rb", buffering=0) as log, open(writer, "wb", buffering=0) as sink:
                sink.write(b"first" * 800)
                sending = asyncio.create_task(push(guest.peer, link, pipe=("log", log)))
                await until(lambda: host.asked if by == "pairing" else written(host))
                async with strangers(tmp_path, host.link, 2 * MOST) as conns:
                    await until(lambda: sum(gone(conns)) == MOST + 1)
                    decided.set()
                    sink.write(b"last")
                    sink.close()
                    out = await sending
            assert [i["status"] for i in out["items"]] == ["saved"], out
            assert written(host) == b"first" * 800 + b"last"

    def written(host):
        return b"".join(f.read_bytes() for f in (host.home / "in").rglob("*") if f.is_file())

    run(go())


class OneWay(asyncio.DatagramProtocol):
    """Brings datagrams to `to` and nothing back, so a handshake begins there and never ends."""

    def __init__(self, to):
        self.to = to

    def connection_made(self, transport):
        self.transport = transport

    def datagram_received(self, data, addr):
        host, _, port = self.to.rpartition(":")
        self.transport.sendto(data, (host, int(port)))


def test_a_device_gets_in_while_handshakes_hang(tmp_path):
    async def go():
        async with devices(tmp_path, "guest") as (host, guest):
            host.peer.trust.pin(guest.peer.id, [], "guest")
            to = next(a for a in host.link.addrs if a.startswith("127."))
            loop = asyncio.get_running_loop()
            dials, ways, peers = [], [], []
            for n in range(MOST + 1):
                way, _ = await loop.create_datagram_endpoint(lambda: OneWay(to), ("127.0.0.1", 0))
                ways.append(way)
                there = "127.0.0.1:{}".format(way.get_extra_info("sockname")[1])
                peers.append(peer := await Peer.open(tmp_path / f"stranger-{n}"))
                dials.append(asyncio.create_task(peer._connect(replace(host.link, addrs=[there]), frames.ALPN)))
            try:
                await until(lambda: len(host.peer._places._handshakes) == MOST)
                out = await push(guest.peer, host.link, [source(tmp_path)])
                assert [i["status"] for i in out["items"]] == ["saved"]
                assert len(host.peer.serving) <= MOST
            finally:
                for dial in dials:
                    dial.cancel()
                await asyncio.gather(*dials, return_exceptions=True)
                for peer in peers:
                    await peer.endpoint.close()
                for way in ways:
                    way.close()

    run(go())
