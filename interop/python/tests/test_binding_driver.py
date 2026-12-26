"""Run the real v2 sender and the same kit script over loopback and socketless streams."""

import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest
from iroh import iroh_ffi as iroh
from peerdrop_kit.script import SCENARIOS_V2, Connection, IrohDriver, Mismatch, Run
from peerdrop_py.peer import Peer, Store
from peerdrop_py.v2 import frames

CASES = {s["name"]: s for s in SCENARIOS_V2}


class Pipe(asyncio.StreamReader):
    """A one-way stream for these small, bounded fixtures."""

    def __init__(self, name="client bidirectional stream 0"):
        super().__init__()
        self.name, self.code = name, None

    async def id(self):
        return self.name

    async def write_all(self, data):
        self.feed_data(data)

    async def finish(self):
        self.feed_eof()

    async def reset(self, code):
        self.code = code
        self.set_exception(ConnectionResetError())

    async def received_reset(self):
        return self.code


def halves(name="client bidirectional stream 0"):
    incoming, outgoing = Pipe(name), Pipe(name)
    return (
        SimpleNamespace(send=lambda: outgoing, recv=lambda: incoming),
        SimpleNamespace(send=lambda: incoming, recv=lambda: outgoing),
    )


class Simulation:
    """One initiator and one script. No listener, proof, relay or congestion simulation."""

    name = "simulation"

    def __init__(self, short=False):
        self.short = short
        self.remote = iroh.SecretKey.from_bytes(bytes([1]) * 32).public()
        self.local = iroh.SecretKey.from_bytes(bytes([2]) * 32).public()
        self.control, self.data = asyncio.Queue(), asyncio.Queue()
        self.client, self.server = halves()
        self.done = asyncio.Event()
        self.cleaned = set()

    async def peer(self, home, listen):
        assert not listen

        async def close():
            self.cleaned.add("peer")

        endpoint = SimpleNamespace(id=lambda: self.local, connect=self.connect, close=close)
        return Peer(endpoint, Store(home))

    async def bind(self, alpn, relay):
        assert alpn == frames.ALPN and relay is None

        async def close():
            self.cleaned.add("script")

        return SimpleNamespace(id=lambda: self.remote, close=close)

    def addresses(self, endpoint):
        return []

    async def connect(self, addr, alpn):
        assert alpn == frames.ALPN
        return self

    def set_max_concurrent_uni_streams(self, limit):
        assert limit > 0

    def remote_id(self):
        return self.remote

    def paths(self):
        return [SimpleNamespace(remote_addr="127.0.0.1:1", is_ip=True)]

    async def accept(self, endpoint):
        return SimpleNamespace(accept_bi=self.control.get, accept_uni=self.data.get, closed=self.closed)

    async def open_bi(self):
        self.control.put_nowait(self.server)
        return self.client

    async def accept_bi(self):
        await asyncio.Future()  # no second control in the baseline

    async def open_uni(self):
        pipe = Pipe()
        if self.short:
            await pipe.finish()
            self.data.put_nowait(pipe)
            return Pipe()
        self.data.put_nowait(pipe)
        return pipe

    def close_reason(self):
        return None

    def close(self, code, reason):
        self.code = code
        self.client.send().feed_eof()
        self.done.set()

    async def closed(self):
        await self.done.wait()
        return f"closed by peer: {self.code}"


class ObservedRun(Run):
    async def report(self, want):
        work = self.work
        await super().report(want)
        assert work
        result = work.result()
        self.outcome = result.get("declined"), [i["status"] for i in result["items"]]


@pytest.mark.parametrize("name", ["a_file_is_sent", "a_decline_user_declined"])
def test_the_same_script_and_sender(tmp_path, monkeypatch, name):
    async def check():
        live = ObservedRun(CASES[name], tmp_path / "loopback-scenario", True)
        live.folder.mkdir()
        await live.run()

        def forbidden(*args, **kwargs):
            pytest.fail("a simulation tried to bind a socket")

        monkeypatch.setattr(iroh.Endpoint, "bind", forbidden)
        driver = Simulation()
        sim = ObservedRun(CASES[name], tmp_path / "socketless-scenario", True, driver=driver)
        sim.folder.mkdir()
        await sim.run()
        assert (live.driver.name, sim.driver.name) == ("iroh", "simulation")
        assert live.outcome == sim.outcome
        assert driver.cleaned == {"script", "peer"}
        assert await sim.connections["a"].number() == 0

    asyncio.run(bounded(check()))


async def bounded(job):
    async with asyncio.timeout(10):
        await job


def test_short_data_cannot_pass_and_both_ends_are_cleaned(tmp_path):
    async def check():
        driver = Simulation(short=True)
        run = Run(CASES["a_file_is_sent"], tmp_path, True, driver=driver)
        with pytest.raises(Mismatch, match="the data stream"):
            await run.run()
        assert driver.cleaned == {"script", "peer"}
        assert run.work and run.work.done()

    asyncio.run(bounded(check()))


@pytest.mark.parametrize("data", [b"\0", b"\0\0\0\x05{"])
def test_truncated_frame_is_not_a_clean_close(data):
    async def check():
        writer, reader = halves()
        await writer.send().write_all(data)
        await writer.send().finish()
        with pytest.raises(Mismatch, match="the control frame"):
            await Connection("a", None, reader).hear()

    asyncio.run(check())


def test_cancelled_relay_setup_closes_endpoint(monkeypatch):
    endpoint = SimpleNamespace(online=AsyncMock(side_effect=asyncio.CancelledError), close=AsyncMock())
    monkeypatch.setattr(iroh.Endpoint, "bind", AsyncMock(return_value=endpoint))
    with pytest.raises(asyncio.CancelledError):
        asyncio.run(IrohDriver().bind(frames.ALPN, "https://relay.invalid"))
    endpoint.close.assert_awaited_once()


def test_script_endpoint_closes_even_if_the_peer_teardown_fails(tmp_path):
    class BrokenStop(Run):
        async def stop_peer(self):
            await super().stop_peer()
            raise RuntimeError("teardown")

    async def check():
        driver = Simulation()
        run = BrokenStop(CASES["a_file_is_sent"], tmp_path, True, driver=driver)
        with pytest.raises(RuntimeError, match="teardown"):
            await run.run()
        assert driver.cleaned == {"script", "peer"}

    asyncio.run(bounded(check()))


def test_stream_numbers_and_reset_remain_observable():
    async def check():
        for side, number in [("client", 12), ("server", 13)]:
            writer, reader = halves(f"{side} bidirectional stream 3")
            connection = Connection("a", None, reader)
            assert await connection.number() == number
            if side == "client":
                await writer.send().finish()
                assert await connection.hear() is None and connection.end == "eof"
            else:
                await writer.send().reset(1)
                assert await connection.hear() is None and connection.end == "interrupted"
                assert await connection.recv.received_reset() == 1

    asyncio.run(check())
