"""Run the real v2 sender and the same kit script over loopback and socketless streams."""

import asyncio
import gc
import weakref
from contextlib import asynccontextmanager
from itertools import count
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest
from iroh import iroh_ffi as iroh
from peerdrop_kit.script import SCENARIOS_V2, Connection, IrohDriver, Mismatch, Run
from peerdrop_py.peer import Peer, Store
from peerdrop_py.rules import Malformed
from peerdrop_py.v2 import frames, route
from peerdrop_py.v2.data import Header
from peerdrop_py.v2.session import Control, Streams

CASES = {s["name"]: s for s in SCENARIOS_V2}


class Pipe(asyncio.StreamReader):
    """A one-way stream for these small, bounded fixtures."""

    def __init__(self, name="client bidirectional stream 0"):
        super().__init__()
        self.name, self.code = name, None
        self.stopping = asyncio.Event()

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

    async def stop(self, code):
        self.code = code
        self.stopping.set()

    async def stopped(self):
        await self.stopping.wait()
        return self.code


def halves(name="client bidirectional stream 0"):
    incoming, outgoing = Pipe(name), Pipe(name)
    return (
        SimpleNamespace(send=lambda: outgoing, recv=lambda: incoming),
        SimpleNamespace(send=lambda: incoming, recv=lambda: outgoing),
    )


class Simulation:
    """One initiator and one script, one connection at a time. No listener, proof, relay or
    congestion simulation. `path` is the synthetic address that both ends run on."""

    name = "simulation"

    def __init__(self, short=False, path="127.0.0.1:1"):
        self.short, self.path = short, path
        self.remote = iroh.SecretKey.from_bytes(bytes([1]) * 32).public()
        self.local = iroh.SecretKey.from_bytes(bytes([2]) * 32).public()
        self.cleaned = set()
        self.fresh()

    def fresh(self):
        """A connection that carries nothing yet."""
        self.control, self.back, self.data = asyncio.Queue(8), asyncio.Queue(8), asyncio.Queue(32)
        self.numbers = {"client": count(), "server": count()}
        self.opened = []
        self.done = asyncio.Event()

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
        return [SimpleNamespace(remote_addr=self.path, is_ip="://" not in self.path)]

    async def accept(self, endpoint):
        # The script accepts before the sender's task first runs, so a retry finds this one.
        if self.done.is_set():
            self.fresh()
        return SimpleNamespace(
            accept_bi=self.control.get,
            open_bi=lambda: self.open_bi("server"),
            accept_uni=self.data.get,
            closed=self.closed,
            close=self.hang_up,
        )

    async def open_bi(self, side="client"):
        first, second = halves(f"{side} bidirectional stream {next(self.numbers[side])}")
        await (self.control if side == "client" else self.back).put(second)
        self.opened.append(first)
        return first

    async def accept_bi(self):
        return await self.back.get()

    async def open_uni(self):
        pipe = Pipe()
        if self.short:
            await pipe.finish()
            await self.data.put(pipe)
            return Pipe()
        await self.data.put(pipe)
        return pipe

    def close_reason(self):
        return None

    def close(self, code, reason):
        self.code = code
        for stream in self.opened:
            stream.send().feed_eof()
        self.done.set()

    def hang_up(self, code, reason):
        for stream in self.opened:
            stream.recv().feed_eof()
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


@pytest.mark.parametrize(
    "name",
    [
        "a_file_is_sent",
        "a_decline_user_declined",
        "a_cancel_of_an_open_offer_is_at_once",
        "the_receiver_cancels",
        "a_full_disk",
        "a_file_that_changed_is_cut_short",
        "a_range_file_goes_on_in_a_retry",
    ],
)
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


def test_no_offer_leaves_on_a_path_that_both_policies_forbid(tmp_path, monkeypatch):
    """The session, not the driver, decides what a path may carry."""
    monkeypatch.setattr(route, "CONTROL_PATH", 0.2)

    async def check():
        case = CASES["a_receiver_that_wants_no_relayed_bytes"]
        start, hear, answer = case["steps"][:3]
        answer = {"on": "a", "say": answer["say"] | {"route_policy": "local_only"}}
        ends = [{"on": "a", "closed": 0}, {"report": {"items": {"a.txt": "not_delivered"}}}]
        run = Run(
            case | {"steps": [start, hear, answer, *ends]},
            tmp_path,
            True,
            driver=Simulation(path="https://relay.invalid"),
        )
        await run.run()

    asyncio.run(bounded(check()))


async def bounded(job):
    # The retry scenario alone takes 9 s on a busy computer.
    async with asyncio.timeout(60):
        await job


@asynccontextmanager
async def connection(driver):
    if isinstance(driver, Simulation):
        yield driver, await driver.accept(None)
        return
    a = await driver.bind(frames.ALPN, None)
    b = await driver.bind(frames.ALPN, None)
    try:
        yield await asyncio.gather(driver.connect(a, b, frames.ALPN), driver.accept(b))
    finally:
        await asyncio.gather(a.close(), b.close())


@pytest.mark.parametrize("code,late", [(0, True), (1, True), (0, False)])
def test_only_the_expired_stream_may_find_a_normal_close(tmp_path, code, late):
    async def check():
        case = CASES["a_sender_that_tells_nothing_new_gets_none"]
        last = next(step for step in case["steps"] if step.get("stream", {}).get("offset") == "$offset")
        run = Run(case if late else CASES["a_sender_that_tells_how_far_it_is_gets_time"], tmp_path, True)
        run.names["offset"] = 1
        async with connection(IrohDriver()) as (a, b):
            run.connections[last["on"]] = Connection("a", a, await a.open_bi())
            b.close(code, b"")
            await a.closed()
            if late and code == 0:
                await run.step(last)
            else:
                with pytest.raises(iroh.IrohError):
                    await run.step(last)

    asyncio.run(bounded(check()))


@pytest.mark.parametrize("driver", [Simulation, IrohDriver])
def test_independent_control_streams_from_both_sides(driver):
    async def check():
        async with connection(driver()) as (a, b):

            async def send(peer, tag):
                stream = await peer.open_bi()
                await stream.send().write_all(tag)
                return stream

            first, second, reverse = await asyncio.gather(send(a, b"a"), send(a, b"b"), send(b, b"c"))
            assert [await Control(s).number() for s in (first, second, reverse)] == [0, 4, 1]
            incoming = [await b.accept_bi(), await b.accept_bi(), await a.accept_bi()]
            assert [await Control(s).number() for s in incoming] == [0, 4, 1]
            assert [await s.recv().read(1) for s in incoming] == [b"a", b"b", b"c"]

    asyncio.run(bounded(check()))


@pytest.mark.parametrize("driver", [Simulation, IrohDriver])
def test_a_late_or_reset_header_does_not_block_another_file(driver, monkeypatch):
    async def check():
        async with connection(driver()) as (a, b):
            streams = Streams(b)
            try:
                monkeypatch.setattr(frames, "DATA", 0.5)
                late = await a.open_uni()
                await late.write_all(b"P")
                reset = await a.open_uni()
                await reset.write_all(b"PD")
                await reset.reset(0)
                ready = await a.open_uni()
                header = Header("t", "i", 0, 3)
                await ready.write_all(header.encode() + b"abc")
                found, body = await streams.next()
                assert found == header
                assert await body.read(3) == b"abc"
                await body.stop(0)
                assert await ready.stopped() == 0
                assert await late.stopped() == 0
                short = await a.open_uni()
                await short.write_all(b"PD")
                await short.finish()
                with pytest.raises(Malformed, match="ended inside"):
                    await streams.next()
            finally:
                streams.drop()

    asyncio.run(bounded(check()))


@pytest.mark.parametrize("driver", [Simulation, IrohDriver])
def test_a_header_may_take_longer_than_a_first_message(driver, monkeypatch):
    """#644: a header that is lost in a cut comes late, and its file with it (§3.4)."""

    async def check():
        async with connection(driver()) as (a, b):
            monkeypatch.setattr(frames, "FIRST_MESSAGE", 0.1)
            streams = Streams(b)
            try:
                late = await a.open_uni()
                header = Header("t", "i", 0, 3).encode()
                await late.write_all(header[:1])
                await asyncio.sleep(0.5)
                await late.write_all(header[1:] + b"abc")
                _, body = await streams.next()
                assert await body.read(3) == b"abc"
            finally:
                streams.drop()

    asyncio.run(bounded(check()))


def test_a_full_header_queue_applies_backpressure_then_recovers(monkeypatch):
    async def check():
        monkeypatch.setattr(frames, "INCOMING_STREAMS", 2)
        driver = Simulation()
        a, b, c = [await driver.open_uni() for _ in range(3)]
        head = Header("t", "last", 0, 0)
        await c.write_all(head.encode())
        streams = Streams(await driver.accept(None))
        try:
            while driver.data.qsize() > 1:
                await asyncio.sleep(0)
            assert driver.data.qsize() == 1
            await a.reset(0)
            assert await streams.next() == (head, c)
            await b.reset(0)
        finally:
            streams.drop()

    asyncio.run(bounded(check()))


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


def test_a_retained_question_releases_the_script_streams(tmp_path):
    async def transfer():
        run = Run(CASES["a_file_is_sent"], tmp_path, True, driver=Simulation())
        await bounded(run.run())
        return run.peer.ask, weakref.ref(run.connections["a"])

    ask, connection = asyncio.run(transfer())
    gc.collect()
    assert connection() is None
    assert asyncio.run(ask({})) is False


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
