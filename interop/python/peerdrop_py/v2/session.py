"""Control streams (§4.2) and the single data stream reader of a connection (§7.1)."""

import asyncio
import time
from contextlib import suppress

from iroh import iroh_ffi as iroh

from ..rules import Lost, Malformed
from . import frames
from .data import read_header
from .hello import frame_limits
from .messages import decode, needs


class Ended(Lost):
    """The other peer finished its side of a control stream."""


class Control:
    """One end of a control stream: stream 0, or that of one operation of a persistent session."""

    def __init__(self, bi):
        self._send, self._recv, self._next = bi.send(), bi.recv(), None
        self.limits = frames.GREETING
        self.negotiated = None  # until both hellos are over
        self.lists = True  # whether a message with a list may come next (§3.1)
        self.writing = False  # whether a frame is on its way out, so that no word fits behind it
        self.cut = False  # whether a write was given up, so that none ever fits

    def greeted(self, negotiated):
        """Both hellos are over: what they agreed on counts from here on."""
        self.negotiated = negotiated
        self.limits = frame_limits(negotiated.limits)

    async def say(self, message: dict):
        frame = frames.encode(message, self.limits)
        if self.cut:
            raise Lost
        self.writing = True
        try:
            await self._send.write_all(frame)
        except asyncio.CancelledError:
            self.cut = True
            raise
        except iroh.IrohError as e:
            raise Lost from e
        self.writing = False

    def has(self, capability) -> bool:
        """Whether both peers have it (§4.3)."""
        return bool(self.negotiated) and self.negotiated.has(capability)

    async def say_stop(self, transfer, stop):
        """Says a stop, in as many messages as it takes."""
        for message in stop.messages(transfer, self.limits):
            await self.say(message)

    async def advise(self, board) -> bool:
        """Says what is new on `board`, if it is time. False for a peer that no longer reads:
        advice must not hold up the deadlines."""
        with suppress(Lost):  # a connection that is gone says so itself
            if progress := board.next():
                try:
                    async with asyncio.timeout(frames.FIRST_MESSAGE):
                        await self.say(progress)
                except TimeoutError:
                    return False
        return True

    async def _read(self) -> dict:
        def largest():
            return max(self.limits) if self.lists else self.limits.control

        try:
            payload = await frames.read_frame(self._recv.read, largest)
        except EOFError as e:
            raise Ended from e
        except iroh.IrohError as e:
            raise Lost from e
        message = decode(payload, self.limits)
        if not all(self.has(name) for name in needs(message)):
            raise Malformed("nobody agreed on this")  # never read as if it were not there (§4.3)
        if self.negotiated and message["type"] in frames.LIST_TYPES:
            whole = message["type"] in ("offer", "delivery_status") and "page_index" not in message
            most = self.negotiated.limits["max_items_per_page"]
            if len(message.get("items", ())) > (self.negotiated.most_in_one_frame() if whole else most):
                raise Malformed("more items than this peer takes")
        return message

    async def hear(self, within=None) -> dict:
        """The next message. Safe to cancel and call again: what was read stays."""
        if not self._next:
            self._next = asyncio.ensure_future(self._read())
            self._next.add_done_callback(lambda t: t.cancelled() or t.exception())
        done, _ = await asyncio.wait({self._next}, timeout=within)
        if not done:
            raise Lost
        heard, self._next = self._next, None
        return heard.result()

    async def finish(self):
        with suppress(iroh.IrohError):
            if self.writing:  # half a frame would be malformed
                await self._send.reset(frames.DONE)
            else:
                await self._send.finish()

    async def number(self) -> int:
        """What a token proof covers (§2.1). iroh says "server bidirectional stream 3"."""
        side, *_, index = (await self._send.id()).split()
        return 4 * int(index) + (side == "server")

    async def refuse(self):
        """Ends only this stream, whose messages broke the protocol (§3.3)."""
        with suppress(iroh.IrohError):
            await self._send.reset(frames.PROTOCOL_ERROR)
        with suppress(iroh.IrohError):
            await self._recv.stop(frames.PROTOCOL_ERROR)

    async def ended(self):
        """Returns once the other peer finishes its side. It may say nothing before."""
        with suppress(Ended):
            await self.hear()
            raise Malformed("stream 0 holds the hellos and nothing more")

    def drop(self):
        if self._next:
            self._next.cancel()


async def refuse_others(conn):
    """Resets every further control stream (§4.2, rule 4)."""
    with suppress(iroh.IrohError):
        while True:
            await Control(await conn.accept_bi()).refuse()


class Streams:
    """Hands out the data streams of a connection, each once its header is there.

    Limit outstanding reads even if a binding releases its stream credit early.
    """

    def __init__(self, conn):
        self._ready, self._tasks = asyncio.Queue(frames.INCOMING_STREAMS), set()
        self._places = asyncio.Semaphore(frames.INCOMING_STREAMS)
        self._start(self._accept(conn))

    def _start(self, work):
        task = asyncio.create_task(work)
        self._tasks.add(task)
        task.add_done_callback(self._tasks.discard)
        return task

    async def _accept(self, conn):
        try:
            while True:
                await self._places.acquire()
                task = self._start(self._read(await conn.accept_uni()))
                task.add_done_callback(lambda _: self._places.release())
        except (iroh.IrohError, ConnectionResetError):
            await self._ready.put(Lost())

    async def _read(self, stream):
        try:
            async with asyncio.timeout(frames.DATA):
                header = await read_header(stream.read)
        except TimeoutError:
            await stop(stream)
        except (iroh.IrohError, ConnectionResetError):
            return  # reset before its header: it tells nothing (§7.6)
        except Exception as e:
            await self._ready.put(e)
        else:
            await self._ready.put((header, stream))

    async def next(self):
        """A header and its stream. It raises what ends the connection."""
        ready = await self._ready.get()
        if isinstance(ready, Exception):
            raise ready
        return ready

    def drop(self):
        for task in self._tasks:
            task.cancel()


async def stop(stream):
    with suppress(iroh.IrohError, ConnectionResetError):
        await stream.stop(frames.DONE)


async def race(**works):
    """The name and the result of the first of `works` to end. The others are cancelled. When
    several have ended, the one named first wins."""
    tasks = {name: asyncio.ensure_future(work) for name, work in works.items()}
    try:
        await asyncio.wait(tasks.values(), return_when=asyncio.FIRST_COMPLETED)
        return next((name, task.result()) for name, task in tasks.items() if task.done())
    finally:
        for task in tasks.values():
            task.cancel()
        await asyncio.gather(*tasks.values(), return_exceptions=True)


async def stalled(items, life, patience):
    """Returns once no item changed for `frames.NO_CHANGE` seconds, whatever `progress` says, or
    nothing at all for `patience()`. Two clocks, and one does not reset the other (§3.4)."""
    counts = [items(), (items(), life())]
    changed = [time.monotonic()] * 2
    while True:
        await asyncio.sleep(1)
        now = time.monotonic()
        for n, count in enumerate((items(), (items(), life()))):
            if count != counts[n]:
                counts[n], changed[n] = count, now
        if now - changed[0] >= frames.NO_CHANGE or now - changed[1] >= patience():
            return


async def stands_still(count, patience):
    """Returns once `count()` has been the same for `patience()` seconds."""
    last, since = count(), time.monotonic()
    while time.monotonic() - since < patience():
        await asyncio.sleep(1)
        if (now := count()) != last:
            last, since = now, time.monotonic()
