"""Strangers can't take every place for connections, nor every question to the person (§9.1)."""

import asyncio
import os
import secrets
from contextlib import asynccontextmanager, suppress
from dataclasses import replace

import pytest
from peerdrop_py import rules
from peerdrop_py.bindings import lan_tcp
from peerdrop_py.peer import Peer, Store
from peerdrop_py.rules import Declined, Lost
from peerdrop_py.v2 import frames, hello, persistent, places, route
from peerdrop_py.v2.manifest import Paged
from peerdrop_py.v2.negotiated import greet
from peerdrop_py.v2.pair import pair
from peerdrop_py.v2.places import Places
from peerdrop_py.v2.room import address_in
from peerdrop_py.v2.send import push
from peerdrop_py.v2.session import Control
from test_peer import run
from test_v2_grant_limits import invitation
from test_v2_pair import Device, until
from test_v2_receive_grants import sticks

MOST = 3
KNOWN = "from somebody known"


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
async def strangers(tmp_path, host, count=MOST, *, in_order=False):
    """Connections that say nothing."""
    peers = [await Peer.open(tmp_path / f"stranger-{n}") for n in range(count)]
    try:
        link = host.link
        if in_order:  # Eviction picks the busiest address before it picks the oldest connection.
            link = replace(link, addrs=link.addrs[:1])
        conns = []
        for peer in peers:
            conns.append(await peer._connect(link, frames.ALPN))
            if in_order:  # The host can count connections in a different order than they dialled.
                await until(lambda: len(host.peer._places._strangers) == len(conns))
        yield conns
    finally:
        for peer in peers:
            await peer.endpoint.close()


def gone(conns):
    return [conn.close_reason() is not None for conn in conns]


def source(tmp_path):
    file = tmp_path / "a.bin"
    file.write_bytes(b"x" * 1_000_000)
    return file


@pytest.mark.parametrize("grant", ["push", "pull"])
def test_v1_refuses_a_spent_token_while_still_a_stranger(tmp_path, grant):
    async def go():
        async with devices(tmp_path, "guest") as (host, guest):
            target = host.home / "in" if grant == "push" else source(tmp_path)
            link = host.peer.issue(grant, target, max_uses=1)
            refused = []

            def report(event):
                if event.get("reason") == "token_used_up":
                    refused.append(asyncio.current_task() in host.peer._places._strangers)

            host.peer.report = report
            if grant == "push":
                await guest.peer.push(link, [], "first")
                assert (await guest.peer.push(link, [], "second"))["declined"] == "token_used_up"
            else:
                await guest.peer.fetch(link, guest.home / "first")
                with pytest.raises(Declined, match="token_used_up"):
                    await guest.peer.fetch(link, guest.home / "second")
            assert refused == [True]

    run(go())


@pytest.mark.parametrize("grant", ["push", "pull"])
@pytest.mark.parametrize("limit", ["max_uses", "max_total_bytes"])
def test_a_spent_token_earns_no_place_but_a_retry_does(tmp_path, grant, limit):
    async def go():
        async with devices(tmp_path, "guest") as (host, guest):
            target = host.home / "in" if grant == "push" else source(tmp_path)
            size = 2 if grant == "push" else target.stat().st_size
            token = host.peer.issue(grant, target, **{limit: 1 if limit == "max_uses" else size}).token

            async def use(session, delivery=None):
                if grant == "push":
                    return await session.push(text="hi", token=token, delivery=delivery, digests=True)
                return await session.fetch(guest.home / "in", token=token, delivery=delivery)

            first = await persistent.connect(guest.peer, host.link)
            try:
                sent = await use(first)
                assert sent["items"][0]["status"] == "saved"
            finally:
                await first.end()
            await until(lambda: not host.peer.serving)
            again = await persistent.connect(guest.peer, host.link)
            try:
                assert (await use(again))["declined"] == "token_used_up"
                assert host.peer._places._strangers
                retry = await use(again, sent["delivery_id"])
                assert retry["items"][0]["status"] == "saved"
                assert not host.peer._places._strangers
            finally:
                await again.end()

    run(go())


@pytest.mark.parametrize("grant", ["push", "pull", "no token"])
@pytest.mark.parametrize("retry", [False, True])
def test_admission_before_the_slow_work(tmp_path, monkeypatch, grant, retry):
    """Looking for a route, reading the files and waiting for a turn can take a while."""

    async def go():
        async with devices(tmp_path, "guest") as (host, guest):
            guest.peer.attempts = 1
            token = None
            if grant == "no token":
                host.peer.contacts_only = False
            else:
                target = host.home / "in" if grant == "push" else source(tmp_path)
                token = host.peer.issue(grant, target, max_uses=1).token

            async def use(session, delivery=None):
                if grant != "pull":
                    return await session.push(text="hi", token=token, delivery=delivery, digests=True)
                return await session.fetch(guest.home / "in", token=token, delivery=delivery)

            delivery = None
            if retry:  # any token's one use is spent on this delivery
                first = await persistent.connect(guest.peer, host.link)
                delivery = (await use(first))["delivery_id"]
                await first.end()
                await until(lambda: not host.peer.serving)
            session = await persistent.connect(guest.peer, host.link)
            reached, slow, on = route.reached, asyncio.Event(), asyncio.Event()

            async def slowly(conn, *args):
                if conn in host.peer._place_of:
                    slow.set()
                    await on.wait()
                return await reached(conn, *args)

            monkeypatch.setattr(route, "reached", slowly)
            using = asyncio.create_task(use(session, delivery))
            await asyncio.wait_for(slow.wait(), 20)
            strangers_then = dict(host.peer._places._strangers)
            on.set()
            assert [i["status"] for i in (await using)["items"]] == ["saved"]
            await session.end()
            assert bool(strangers_then) == (grant == "no token" and not retry)

    run(go())


@pytest.mark.parametrize("wrong", ["unknown", "expired", "of another peer", "for the other way"])
def test_a_token_that_does_not_fit_earns_no_place(tmp_path, wrong):
    async def go():
        async with devices(tmp_path, "guest") as (host, guest):
            limits = {"expired": {"expires_at": 1}, "of another peer": {"peer": "ab" * 32}}.get(wrong, {})
            grant = "pull" if wrong == "for the other way" else "push"
            token = host.peer.issue(grant, host.home / "in", **limits).token
            if wrong == "unknown":
                token = rules.new_token()
            session = await persistent.connect(guest.peer, host.link)
            reason = "token_expired" if wrong == "expired" else "token_invalid"
            assert (await session.push(text="hi", token=token))["declined"] == reason
            assert host.peer._places._strangers
            await session.end()

    run(go())


@pytest.mark.parametrize(
    "claim", ["true", "never taken", "other files", "changed count", "changed digest", "came with a token"]
)
def test_only_a_delivery_that_goes_on_earns_a_place_from_its_first_page(tmp_path, claim):
    async def go():
        async with devices(tmp_path, "guest") as (host, guest):
            host.peer.contacts_only = False
            items = [{"id": i, "kind": "file", "path": i, "size": 1} for i in "ab"]
            offer = {"type": "offer", "transfer_id": "t", "delivery_id": "d", "items": items}
            page = Paged(offer, hello.OURS | {"max_items_per_page": 1}).messages[0]
            if claim != "never taken":
                snapshot = "0" * 64 if claim == "other files" else page["manifest"]["snapshot_blake3"]
                place = "elsewhere" if claim == "came with a token" else "none"
                marks = {i["id"]: [rules.item_digest(i), None] for i in items}
                if claim == "changed count":
                    page["manifest"]["total_items"] += 1
                if claim == "changed digest":  # the snapshot does not cover file digests
                    marks["a"][1] = "1" * 64
                    page["items"][0]["blake3"] = "2" * 64
                host.peer._remember(guest.peer.id, "d", place, marks, snapshot)
            conn = await guest.peer._connect(host.link, frames.ALPN)
            control = Control(await conn.open_bi())
            try:
                control.greeted(await greet(conn, control, hello.ours() | {"capabilities": ["paged_manifest"]}))
                await control.say(page)
                assert (await control.hear(frames.FIRST_MESSAGE))["type"] == "manifest_ack"
                assert bool(host.peer._places._strangers) == (claim != "true")
            finally:
                control.drop()
                conn.close(0, b"")
            await until(lambda: not host.peer.serving)
            assert bool(host.peer.store.all("manifests")) == (claim == "true")

    run(go())


def test_eviction_discards_a_strangers_unfinished_manifest(tmp_path, monkeypatch):
    monkeypatch.setattr(places, "CONNECTIONS", 1)

    async def go():
        async with devices(tmp_path, "guest") as (host, guest):
            host.peer.contacts_only = False
            conn = await guest.peer._connect(host.link, frames.ALPN)
            control = Control(await conn.open_bi())
            try:
                ours = hello.ours() | {"capabilities": ["paged_manifest"]}
                control.greeted(await greet(conn, control, ours))
                items = [{"id": i, "kind": "file", "path": i, "size": 1} for i in "ab"]
                offer = {"type": "offer", "transfer_id": "t", "items": items}
                await control.say(Paged(offer, hello.OURS | {"max_items_per_page": 1}).messages[0])
                assert (await control.hear(frames.FIRST_MESSAGE))["type"] == "manifest_ack"
                assert host.peer.store.all("manifests")
                async with strangers(tmp_path, host, 1):
                    await conn.closed()
                    assert not host.peer.store.all("manifests")
            finally:
                control.drop()
                conn.close(0, b"")

    run(go())


@pytest.mark.parametrize("by", ["pairing", "token"])
def test_a_device_gets_in_while_strangers_hold_every_place(tmp_path, by):
    async def go():
        async with devices(tmp_path, "guest") as (host, guest):
            if by == "pairing":
                host.peer.trust.pin(guest.peer.id, [], "guest")
            link = host.link if by == "pairing" else invitation(host)
            async with strangers(tmp_path, host, in_order=True) as conns:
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
                async with strangers(tmp_path, host, 2 * MOST) as conns:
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


def test_a_device_gets_in_while_handshakes_hang(tmp_path, monkeypatch):
    async def go():
        async with devices(tmp_path, "guest") as (host, guest):
            # Not the count: the host can see one dial twice, and then it falls below MOST again.
            full, end = asyncio.Event(), host.peer._places._end
            monkeypatch.setattr(host.peer._places, "_end", lambda key: (full.set(), end(key)))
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
                await until(full.is_set)
                out = await push(guest.peer, host.link, [source(tmp_path)])
                assert [i["status"] for i in out["items"]] == ["saved"]
                async with asyncio.timeout(5):  # the guest's own may still be closing
                    await until(lambda: len(host.peer.serving) <= MOST)
            finally:
                for dial in dials:
                    dial.cancel()
                await asyncio.gather(*dials, return_exceptions=True)
                for peer in peers:
                    await peer.endpoint.close()
                for way in ways:
                    way.close()

    run(go())


def test_a_burst_of_handshakes_leaves_no_socket_open(tmp_path, monkeypatch):
    """They all wait before the first one is served, and most of them end at once."""
    # The garbage collector closes a forgotten socket too, at a time of its own.
    monkeypatch.delattr(asyncio.StreamWriter, "__del__", raising=False)

    async def go():
        endpoint = await lan_tcp.Endpoint.bind(secrets.token_bytes(32))
        peer = Peer(endpoint, Store(tmp_path / "host"))
        host, _, port = endpoint.bound_sockets()[0].rpartition(":")
        conns = [await asyncio.open_connection(host, int(port)) for _ in range(3 * MOST)]
        await until(lambda: endpoint._arrived.qsize() == len(conns))

        async def ends(reader):
            with suppress(ConnectionError):
                await reader.read()

        reads = [asyncio.create_task(ends(reader)) for reader, _ in conns]
        accepting = asyncio.create_task(peer._accept())
        try:
            await until(lambda: len(peer.serving) == MOST and endpoint._arrived.empty())
            await asyncio.wait(reads, timeout=2)
            assert [read.done() for read in reads] == [True] * 2 * MOST + [False] * MOST
        finally:
            for task in (accepting, *peer.serving, *reads):
                task.cancel()
            for _, writer in conns:
                writer.transport.abort()
            await endpoint.close()

    run(go())


@pytest.mark.parametrize("version", [1, 2])
def test_strangers_do_not_end_a_delivery_that_goes_on(tmp_path, monkeypatch, version):
    """The person took it before, and is asked about the rest."""

    async def go():
        async with devices(tmp_path, "guest") as (host, guest):
            host.peer.contacts_only, guest.peer.attempts, file = False, 1, source(tmp_path).rename(tmp_path / "big.bin")
            delivery = secrets.token_hex(16)

            def send():
                if version == 1:
                    return asyncio.create_task(guest.peer.push(host.link, [file], delivery=delivery))
                return asyncio.create_task(push(guest.peer, host.link, [file], delivery=delivery))

            with monkeypatch.context() as patch:
                if version == 2:
                    reached, _ = sticks(patch)
                    first = send()
                    await asyncio.wait_for(reached.wait(), 20)
                    first.cancel()
                    await asyncio.gather(first, return_exceptions=True)
                else:

                    async def cut(*_):
                        raise Lost("cut")

                    patch.setattr(host.peer, "_take_files", cut)
                    await send()
            await until(lambda: not host.peer.serving)
            decided = asyncio.Event()

            async def ask(offer):
                host.asked.append(offer)
                return await decided.wait()

            host.peer.ask = ask
            again = send()
            await until(lambda: len(host.asked) == 2)
            async with strangers(tmp_path, host, 2 * MOST) as conns:
                await until(lambda: sum(gone(conns)) == MOST + 1)
                decided.set()
                out = await again
            assert [i["status"] for i in out["items"]] == ["saved"], out

    run(go())


def test_strangers_share_the_questions(tmp_path, monkeypatch):
    """Of offers in both versions and of pairings: 8 are open, and the next one is `busy`."""
    monkeypatch.setattr(places, "CONNECTIONS", 64)
    monkeypatch.setattr(places, "HANDSHAKES", 64)
    open_now, peers = [], []

    async def asked(question):
        item = question.get("items", [{}])[0]
        if item.get("text") == KNOWN or item.get("size") == len(KNOWN):  # in version 2 a text is a file
            return True
        open_now.append(question)
        try:
            await asyncio.Event().wait()
        finally:
            open_now.remove(question)

    async def confirm(*_):
        return {"label": None, "replace": False}

    async def go():
        async with devices(tmp_path, "paired", "holder") as (host, paired, holder):
            host.peer.trust.pin(paired.peer.id, [], "paired")
            host.peer.contacts_only, host.peer.pairing = False, "qr"
            host.peer.ask = host.peer.confirm = asked
            kinds = {
                "v1": lambda peer: peer.push(host.link, [], "hello"),
                "v2": lambda peer: push(peer, host.link, text="hello"),
                "pairing": lambda peer: pair(peer, host.link, confirm),
            }

            async def stranger(kind):
                peers.append(peer := await Peer.open(tmp_path / f"stranger-{len(peers)}"))
                peer.attempts = 1
                return asyncio.create_task(kinds[kind](peer))

            async def refused(kind):
                try:
                    return (await asyncio.wait_for(await stranger(kind), 20)).get("declined") == "busy"
                except Declined as e:
                    return e.reason == "busy"

            waiting = []
            for kind in ["v1", "v2", "pairing"] * 2 + ["v1", "v2"]:
                waiting.append((kind, await stranger(kind)))
                await until(lambda: len(open_now) == len(waiting))
            assert len(waiting) == places.PROMPTS == 8
            for kind in kinds:
                assert await refused(kind), kind
                # Who is no stranger is asked about all the same.
                for peer, link in ((paired.peer, host.link), (holder.peer, invitation(host))):
                    if kind != "pairing":
                        sent = peer.push(link, [], KNOWN) if kind == "v1" else push(peer, link, text=KNOWN)
                        assert [i["status"] for i in (await sent)["items"]] == ["saved"]
                # One that goes gives its place back, and only one.
                at = [k for k, _ in waiting].index(kind)
                gone = waiting.pop(at)[1]
                gone.cancel()
                await asyncio.gather(gone, return_exceptions=True)
                await until(lambda: len(open_now) == 7)
                waiting.append((kind, await stranger(kind)))
                await until(lambda: len(open_now) == 8)
                assert await refused(kind), kind
            for _, task in waiting:
                task.cancel()
            await asyncio.gather(*(task for _, task in waiting), return_exceptions=True)
            await until(lambda: not host.peer._places._prompts)
            for peer in peers:
                await peer.endpoint.close()

    run(go())
