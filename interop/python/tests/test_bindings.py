"""Experimental ways to connect without an iroh endpoint: whole transfers between two real peers."""

import asyncio
import copy
import json
import os
import secrets
import socket
import subprocess
import sys
import time
from contextlib import suppress
from pathlib import Path
from types import SimpleNamespace

import pytest
from iroh import iroh_ffi as iroh
from peerdrop_kit.script import SCENARIOS_V2, Run
from peerdrop_py import rules
from peerdrop_py import bindings
from peerdrop_py.bindings import hints, lan_quic, lan_tcp, with_hints
from peerdrop_py.peer import Peer, Store
from peerdrop_py.v2 import capability, frames
from peerdrop_py.v2 import link as links
from peerdrop_py.v2 import pair as pairing
from peerdrop_py.v2.send import push


BOTH = pytest.mark.parametrize("binding", [lan_tcp, lan_quic], ids=["tcp", "quic"])


async def peer(home, binding=lan_tcp):
    store = Store(home)
    return Peer(await binding.Endpoint.bind(store.secret_key()), store)


def invitation(to, token=None):
    return rules.Link(to.id, "push", [], to.endpoint.bound_sockets(), token)


@BOTH
def test_a_folder_goes_both_ways(tmp_path, binding):
    async def check():
        a, b = await peer(tmp_path / "a", binding), await peer(tmp_path / "b", binding)

        async def yes(_):
            return True

        for p in (a, b):
            p.inbox, p.ask = p.store.home / "in", yes
        serving = [asyncio.create_task(p.serve()) for p in (a, b)]
        source = tmp_path / "src"
        source.mkdir()
        files = {"small": b"hello", "empty": b"", "large": os.urandom(5_000_000)}
        for name, data in files.items():
            (source / name).write_bytes(data)
        for sender, receiver in ((a, b), (b, a)):
            out = await push(sender, invitation(receiver), [source])
            assert {i["status"] for i in out["items"]} == {"saved"}, out
            assert {f.name: f.read_bytes() for f in (receiver.inbox / "src").iterdir()} == files
        for task in serving:
            task.cancel()
        for p in (a, b):
            await p.endpoint.close()

    asyncio.run(asyncio.wait_for(check(), 60))


def test_paired_devices_know_where_the_other_listens(tmp_path):
    """§11.3: the one that answered never had a link of the other, only a connection from a port
    where nobody listens."""

    async def check():
        a, b = await peer(tmp_path / "a"), await peer(tmp_path / "b")

        async def yes(*_):
            return {}

        for p in (a, b):
            p.confirm, p.pairing = yes, "code"
        serving = [asyncio.create_task(p.serve()) for p in (a, b)]
        code = a.codes.open(capability.X_PAKE_PAIR, 60)
        await pairing.pair(b, invitation(a), yes, code)
        for one, other in ((a, b), (b, a)):
            link = one.trust.link(other.id)
            assert link.addrs == other.endpoint.bound_sockets()
            assert await pairing.probe(one, link)
        for task in serving:
            task.cancel()
        for p in (a, b):
            await p.endpoint.close()

    asyncio.run(asyncio.wait_for(check(), 60))


@BOTH
def test_a_silent_address_does_not_hold_the_others_up(tmp_path, binding):
    async def check():
        a, b = await peer(tmp_path / "a", binding), await peer(tmp_path / "b", binding)
        # It takes a TCP connection or a packet, and never answers.
        with socket.socket(type=socket.SOCK_STREAM if binding is lan_tcp else socket.SOCK_DGRAM) as silent:
            silent.bind(("127.0.0.1", 0))
            if binding is lan_tcp:
                silent.listen()
            dead = "127.0.0.1:%d" % silent.getsockname()[1]
            addr = SimpleNamespace(id=b.endpoint.id, direct_addresses=lambda: [dead, *b.endpoint.bound_sockets()])
            started = time.monotonic()
            conn, _ = await asyncio.gather(a.endpoint.connect(addr, frames.ALPN), LanTcp().accept(b.endpoint))
            assert time.monotonic() - started < 5
            assert conn.remote_id().to_bytes() == b.endpoint.id().to_bytes()
        for p in (a, b):
            await p.endpoint.close()

    asyncio.run(asyncio.wait_for(check(), 60))


def test_a_quiet_quic_connection_stays_until_the_other_peer_is_gone(tmp_path, monkeypatch):
    monkeypatch.setattr(lan_quic, "IDLE", 1)
    monkeypatch.setattr(lan_quic, "KEEP_ALIVE", 0.2)

    async def check():
        a, b = await peer(tmp_path / "a", lan_quic), await peer(tmp_path / "b", lan_quic)
        addr = SimpleNamespace(id=b.endpoint.id, direct_addresses=b.endpoint.bound_sockets)
        conn = await a.endpoint.connect(addr, frames.ALPN)
        await asyncio.sleep(3)
        assert conn.close_reason() is None
        b.endpoint._transport.abort()  # it goes without a word
        await conn.closed()
        await a.endpoint.close()

    asyncio.run(asyncio.wait_for(check(), 15))


def test_a_quic_dial_lets_its_socket_go_when_its_connection_ends(tmp_path, monkeypatch):
    """Each dial has a UDP socket of its own, and the listener that incoming connections share stays."""
    monkeypatch.setattr(lan_quic, "HANDSHAKE", 0.5)
    transports = []
    made = lan_quic.Connection.connection_made

    def connection_made(self, transport):
        transports.append(transport)
        made(self, transport)

    monkeypatch.setattr(lan_quic.Connection, "connection_made", connection_made)

    def is_open(transport):
        return transport.get_extra_info("socket").fileno() != -1

    async def check():
        a, b = await peer(tmp_path / "a", lan_quic), await peer(tmp_path / "b", lan_quic)
        listeners = [p.endpoint._transport for p in (a, b)]

        def dialled():
            return [t for t in dict.fromkeys(transports) if t not in listeners]

        async def released(count):
            try:
                async with asyncio.timeout(10):
                    while len(dialled()) < count or any(map(is_open, dialled())):
                        await asyncio.sleep(0.05)
            except TimeoutError:
                still = [is_open(t) for t in dialled()]
                pytest.fail(f"{len(still)} of {count} sockets dialled, {sum(still)} still open: {still}")
            assert not a.endpoint._dialled and not b.endpoint._dialled
            assert all(map(is_open, listeners))

        async def yes(_):
            return True

        for p in (a, b):
            p.inbox, p.ask = p.store.home / "in", yes
        serving = [asyncio.create_task(p.serve()) for p in (a, b)]
        source = tmp_path / "src"
        source.mkdir()
        (source / "large").write_bytes(os.urandom(2_000_000))
        for _ in range(3):
            out = await push(a, invitation(b), [source])
            assert {i["status"] for i in out["items"]} == {"saved"}, out
        await released(3)
        out = await push(b, invitation(a), [source])  # to a's listener, after a's dials let go
        assert {i["status"] for i in out["items"]} == {"saved"}, out
        for task in serving:
            task.cancel()
        await released(4)

        with socket.socket(type=socket.SOCK_DGRAM) as silent:
            silent.bind(("127.0.0.1", 0))
            dead = "127.0.0.1:%d" % silent.getsockname()[1]
            with pytest.raises(bindings.Gone):
                await a.endpoint.connect(
                    SimpleNamespace(id=b.endpoint.id, direct_addresses=lambda: [dead]), frames.ALPN
                )
        await released(5)

        addr = SimpleNamespace(id=b.endpoint.id, direct_addresses=b.endpoint.bound_sockets)
        _, theirs = await asyncio.gather(a.endpoint.connect(addr, frames.ALPN), LanTcp().accept(b.endpoint))
        theirs.close(0)  # the other side ends it
        await released(6)

        wrong = SimpleNamespace(id=b.endpoint.id, direct_addresses=a.endpoint.bound_sockets)
        with pytest.raises(bindings.Gone, match="another peer"):
            await b.endpoint.connect(wrong, frames.ALPN)
        await released(7)

        loop = asyncio.get_running_loop()
        later, pings = loop.call_later, []

        def schedule(delay, callback, *args, **kwargs):
            timer = later(delay, callback, *args, **kwargs)
            if getattr(callback, "__func__", None) is lan_quic.Connection._keep_alive:
                pings.append(timer)
            return timer

        monkeypatch.setattr(loop, "call_later", schedule)
        live, theirs = await asyncio.gather(a.endpoint.connect(addr, frames.ALPN), LanTcp().accept(b.endpoint))
        await a.endpoint.close()
        async with asyncio.timeout(5):  # well before the idle timeout: it heard the close
            assert (await theirs.closed()).startswith("closed by peer")
        assert live.close_reason() and not any(map(is_open, dialled()))
        assert len(pings) == 2 and all(timer.cancelled() for timer in pings)
        await b.endpoint.close()
        await asyncio.sleep(0.1)
        assert not any(map(is_open, transports))

    asyncio.run(asyncio.wait_for(check(), 60))


def test_closing_a_quic_endpoint_always_lets_its_listener_go(tmp_path, monkeypatch):
    """Also when sends that wait hold up a plain close, when the close is cancelled, and when a peer dials."""

    async def check():
        a, b = await peer(tmp_path / "a", lan_quic), await peer(tmp_path / "b", lan_quic)
        arrived, listener = b.endpoint._arrived, b.endpoint._transport
        monkeypatch.setattr(listener, "close", lambda: None)  # as on Windows, after a send failed
        closing = asyncio.create_task(b.endpoint.close())
        await asyncio.sleep(0)
        addr = SimpleNamespace(id=b.endpoint.id, direct_addresses=b.endpoint.bound_sockets)
        with suppress(bindings.Gone):
            await a.endpoint.connect(addr, frames.ALPN)
        await closing
        assert arrived.empty()
        assert listener.get_extra_info("socket").fileno() == -1

        closing = asyncio.create_task(a.endpoint.close())
        await asyncio.sleep(0)
        closing.cancel()
        with pytest.raises(asyncio.CancelledError):
            await closing
        await asyncio.sleep(0)
        assert a.endpoint._transport.get_extra_info("socket").fileno() == -1

    asyncio.run(asyncio.wait_for(check(), 15))


def test_closing_the_endpoint_stops_a_quic_handshake(tmp_path, monkeypatch):
    async def check():
        a = await peer(tmp_path / "a", lan_quic)
        started = asyncio.get_running_loop().create_future()
        ready = lan_quic.Connection.ready

        async def waiting(conn):
            started.set_result(conn)
            await ready(conn)

        monkeypatch.setattr(lan_quic.Connection, "ready", waiting)
        with socket.socket(type=socket.SOCK_DGRAM) as silent:
            silent.bind(("127.0.0.1", 0))
            address = "127.0.0.1:%d" % silent.getsockname()[1]
            # Twice: the second attempt starts after the close, and must not make a connection.
            addr = SimpleNamespace(id=a.endpoint.id, direct_addresses=lambda: [address] * 2)
            attempt = asyncio.create_task(a.endpoint.connect(addr, frames.ALPN))
            conn = await started
            await a.endpoint.close()
            assert conn._transport.is_closing()
            with pytest.raises(bindings.Gone):
                await attempt
            assert not a.endpoint._dialled

    asyncio.run(asyncio.wait_for(check(), 5))


def test_quic_dials_are_owned_while_the_race_finishes(tmp_path, monkeypatch):
    """A winner can already be gone, and a runner-up can still be closing."""

    async def check():
        a, b = await peer(tmp_path / "a", lan_quic), await peer(tmp_path / "b", lan_quic)
        addr = SimpleNamespace(id=b.endpoint.id, direct_addresses=b.endpoint.bound_sockets)
        late = []

        async def finish(dial, addresses):
            address = next(iter(addresses))
            winner = await dial(address)
            winner.close(0)
            await winner.closed()
            other = await dial(address)
            other.close(0)
            late.append(other)
            return winner

        monkeypatch.setattr(lan_quic, "race", finish)
        try:
            winner = await a.endpoint.connect(addr, frames.ALPN)
            assert winner not in a.endpoint._dialled
        finally:
            await a.endpoint.close()
            await b.endpoint.close()
        assert late[0]._transport.is_closing()

    asyncio.run(asyncio.wait_for(check(), 10))


def test_cancelling_while_other_dials_stop_closes_both_connections(monkeypatch):
    monkeypatch.setattr(bindings, "HEAD_START", 0)

    async def check():
        started, stopping = asyncio.Event(), asyncio.Event()
        closed = []

        async def dial(address):
            if address == "winner":
                await started.wait()
            else:
                started.set()
                try:
                    await asyncio.Event().wait()
                except asyncio.CancelledError:
                    stopping.set()
                    # The other connection becomes ready as its cancellation arrives.
                    with suppress(asyncio.CancelledError):
                        await asyncio.Event().wait()
            return SimpleNamespace(close=lambda _: closed.append(address))

        race = asyncio.create_task(bindings.race(dial, ["winner", "late"]))
        await stopping.wait()
        race.cancel()
        with pytest.raises(asyncio.CancelledError):
            await race
        assert sorted(closed) == ["late", "winner"]

    asyncio.run(asyncio.wait_for(check(), 5))


def test_attempts_are_limited_and_only_one_connection_stays(monkeypatch):
    monkeypatch.setattr(bindings, "HEAD_START", 0.001)
    now, most, closed = 0, 0, []

    async def check():
        full, both = asyncio.Event(), asyncio.Event()

        async def dial(address):
            """20 answers once 21 is under way, and 21 is ready just as it is given up."""
            nonlocal now, most
            now += 1
            most = max(most, now)
            if now == bindings.AT_ONCE:
                full.set()
            try:
                if address < 20:
                    await full.wait()
                    raise bindings.Gone("nobody") if address % 2 else OSError
                if address == 20:
                    await both.wait()
                else:
                    both.set()
                    await asyncio.Event().wait()
            except asyncio.CancelledError:
                if address != 21:
                    raise
            finally:
                now -= 1
            return SimpleNamespace(address=address, close=lambda _: closed.append(address))

        won = await bindings.race(dial, range(30))
        assert won.address == 20 and most == bindings.AT_ONCE and now == 0 and closed == [21]
        with pytest.raises(bindings.Gone, match="nobody"):
            await bindings.race(dial, [1])
        with pytest.raises(bindings.Gone, match="OSError"):
            await bindings.race(dial, [2])
        with pytest.raises(bindings.Gone, match="no address"):
            await bindings.race(dial, [])

    asyncio.run(asyncio.wait_for(check(), 30))


class LanTcp:
    """The kit's script over this binding, on both sides."""

    name = "lan-tcp"

    async def peer(self, home, listen):
        return await peer(home)

    async def bind(self, alpn, relay):
        assert alpn == frames.ALPN and relay is None
        return await lan_tcp.Endpoint.bind(secrets.token_bytes(32))

    def addresses(self, endpoint):
        return endpoint.bound_sockets()

    async def accept(self, endpoint):
        return await (await (await endpoint.accept_next()).accept()).connect()

    async def connect(self, endpoint, remote, alpn):
        addr = SimpleNamespace(id=remote.id, direct_addresses=remote.bound_sockets)
        return await endpoint.connect(addr, alpn)


@pytest.mark.parametrize("scenario", SCENARIOS_V2, ids=lambda s: s["name"])
def test_conversations(scenario, tmp_path, monkeypatch):
    """Every one that iroh's binding has to pass, but none of them over iroh."""

    def forbidden(*_, **__):
        pytest.fail("this binding made an iroh endpoint")

    monkeypatch.setattr(iroh.Endpoint, "bind", forbidden)
    asyncio.run(Run(scenario, tmp_path, True, driver=LanTcp()).run())


def test_a_cut_manifest_survives_restart_on_a_persistent_session(tmp_path):
    scenario = copy.deepcopy(next(s for s in SCENARIOS_V2 if s["name"] == "a_cut_manifest_goes_on_after_a_restart"))
    steps = scenario["steps"]
    greeting = steps[1]["say"]
    greeting["capabilities"].append("multi_transfer")
    greeting["limits"]["max_concurrent_transfers"] = 4
    # Send the first attempt on its own stream. Retry on stream 0 as in the original scenario.
    for step in steps[3:9]:
        step["on"] = "a/1"
    steps.insert(3, {"on": "a/1", "operation": "opens"})
    asyncio.run(Run(scenario, tmp_path, True, driver=LanTcp()).run())


def test_a_link_says_where_it_listens():
    """Readers that do not know the hint go on without it, and it never lands among iroh's addresses."""
    text = links.write(links.Link("ab" * 32, "push", [], ["192.168.1.2:7"], rules.new_token()))
    both = with_hints(text, "x-lan-tcp", ["192.168.1.2:9", "[fd00::1]:9"])
    assert hints(both, "x-lan-tcp") == ["192.168.1.2:9", "[fd00::1]:9"]
    assert links.parse(both) == links.parse(text)
    assert hints(both, "x-lan-quic") == []
    assert hints(with_hints(text, "x-lan-tcp", ["home:9", "192.168.1.2:0", "%zz"]), "x-lan-tcp") == []


@BOTH
def test_the_command(tmp_path, binding):
    command = [
        sys.executable,
        str(Path(__file__).parents[1] / "lan.py"),
        "--binding",
        binding.Endpoint.binding,
        "--home",
    ]
    (source := tmp_path / "photo.bin").write_bytes(data := os.urandom(100_000))
    link = ["--link-file", str(tmp_path / "link")]
    receive = [
        *command,
        str(tmp_path / "a"),
        "receive",
        *link,
        "--address",
        "127.0.0.1",
        "--into",
        str(tmp_path / "in"),
    ]
    with subprocess.Popen(receive, stdout=subprocess.PIPE, text=True) as receiver:
        try:
            assert receiver.stdout and json.loads(receiver.stdout.readline())["event"] == "listening"
            sent = subprocess.run(
                [*command, str(tmp_path / "b"), "send", *link, str(source)], capture_output=True, text=True, timeout=60
            )
            assert sent.returncode == 0, sent.stdout + sent.stderr
        finally:
            receiver.kill()
    assert (tmp_path / "in" / source.name).read_bytes() == data
