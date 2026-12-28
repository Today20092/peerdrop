"""Many streams over one ordered, encrypted channel (lan-bindings.md, "Streams over one channel").

`Mux` takes any channel with `read()`, `write(data)`, `close()` and `abort()`. TCP with TLS is one.
"""

import asyncio
import struct
from collections import deque
from contextlib import suppress
from types import SimpleNamespace

from . import Gone

DATA, FIN, RESET, STOP, CREDIT, STREAMS, CLOSE, PING = range(8)
HEAD = struct.Struct(">BIH")
MOST = 16_384  # bytes of data in one frame
WINDOW, WHOLE = 1 << 20, 1 << 24  # bytes on their way at first: of a stream, of all together
OPEN = 32  # streams of a kind that a side may open at first
ALL = 0xFFFFFFFF  # the number that stands for all streams together
BUFFER = 1 << 18  # bytes of a stream that wait here before `write_all` does
QUIET, SILENT = 10, 30  # seconds without a word before this side says PING, and before it gives up
WORDS = 1024  # short frames that wait to leave. A peer that reads never lets so many gather
LAST = 5  # seconds that the end of a connection may take
DONE, PROTOCOL_ERROR = 0, 1


class Broken(Exception):
    """The other peer broke the rules of this layer."""


def frame(kind: int, stream: int, body: bytes = b"") -> bytes:
    return HEAD.pack(kind, stream, len(body)) + body


def number(kind: int, stream: int, value: int) -> bytes:
    return frame(kind, stream, struct.pack(">I", value))


class Frames:
    """Cuts what the channel brings into whole frames."""

    def __init__(self):
        self._held = bytearray()

    def feed(self, data):
        """Yields `(kind, stream, body)`. The body is a number where the frame holds one."""
        self._held += data
        while len(self._held) >= HEAD.size:
            kind, stream, length = HEAD.unpack_from(self._held)
            fits = {DATA: 1 <= length <= MOST, FIN: length == 0, PING: length == 0}.get(kind, length == 4)
            if kind > PING or not fits or (kind in (CLOSE, PING) and stream):
                raise Broken(f"a bad frame of kind {kind}")
            if len(self._held) < HEAD.size + length:
                return
            body = bytes(self._held[HEAD.size : HEAD.size + length])
            del self._held[: HEAD.size + length]
            yield kind, stream, struct.unpack(">I", body)[0] if length == 4 and kind != DATA else body


class Stream:
    """Both directions of one stream. A one-way stream has one of them closed from the start."""

    def __init__(self, mux, id, sends, receives):
        self.mux, self.number = mux, id
        self.moved = asyncio.Event()  # replaced each time that something changes
        self.out, self.waiting = deque(), 0
        self.may_send, self.ending = WINDOW, False
        self.sent, self.stopped_with = not sends, None  # whether FIN or RESET left
        self.got = bytearray()
        self.may_take, self.eaten = WINDOW, 0
        self.received, self.reset_with, self.stopping = not receives, None, False
        self.accepted = True  # not while a stream of the other side waits for this one to take it

    def changed(self):
        self.moved.set()
        self.moved = asyncio.Event()

    async def change(self):
        await self.moved.wait()

    # --- What a session calls, as on iroh's streams ---

    def send(self):
        return self

    def recv(self):
        return self

    async def id(self) -> str:
        side = "server" if self.number & 1 else "client"
        way = "unidirectional" if self.number & 2 else "bidirectional"
        return f"{side} {way} stream {self.number >> 2}"

    async def write_all(self, data):
        for at in range(0, len(data), MOST):
            self._writable()
            part = bytes(data[at : at + MOST])
            self.out.append(part)
            self.waiting += len(part)
            self.mux.wake.set()
            while self.waiting > BUFFER:
                await self.change()
                self._writable()

    def _writable(self):
        self.mux.alive()
        if self.sent or self.ending:
            raise Gone("this side of the stream is over")

    async def finish(self):
        self._writable()
        self.ending = True
        self.mux.wake.set()

    async def reset(self, code):
        if not self.sent:
            self.cut(code)

    def cut(self, code):
        self.out.clear()
        self.waiting, self.sent = 0, True
        self.mux.say(number(RESET, self.number, code))
        self.changed()
        self.mux.forget(self)

    async def stopped(self):
        """The code that the other peer stopped this stream with. None once it all left."""
        while self.stopped_with is None and not self.sent:
            self.mux.alive()
            await self.change()
        return self.stopped_with

    async def read(self, most) -> bytes:
        """At most `most` bytes, or nothing at the end."""
        while not self.got:
            if self.reset_with is not None or self.stopping:
                raise Gone("the stream was cut off")
            if self.received:
                self.mux.forget(self)
                return b""
            self.mux.alive()
            await self.change()
        part = bytes(self.got[:most])
        del self.got[:most]
        self.ate(len(part))
        if self.received and not self.got:
            self.mux.forget(self)
        return part

    def ate(self, count):
        """Lets the other peer send as much again, half a window at a time."""
        self.mux.ate(count)
        self.eaten += count
        if self.eaten >= WINDOW // 2 and not self.received:
            self.mux.say(number(CREDIT, self.number, self.eaten))
            self.may_take += self.eaten
            self.eaten = 0

    async def received_reset(self):
        while self.reset_with is None and not self.received:
            self.mux.alive()
            await self.change()
        return self.reset_with

    async def stop(self, code):
        if self.stopping:
            return
        self.stopping = True
        self.drop()
        if self.received:
            self.mux.forget(self)
        else:
            self.mux.say(number(STOP, self.number, code))

    def drop(self):
        """Forgets what nobody will read."""
        self.mux.ate(len(self.got))
        self.got.clear()

    # --- What the other peer does to it ---

    def take(self, kind, body):
        if kind in (DATA, FIN, RESET):
            if self.received:
                raise Broken("more on a stream that ended")
            if kind == DATA:
                self.may_take -= len(body)
                if self.may_take < 0:
                    raise Broken("more on a stream than it had room for")
                if self.stopping:
                    self.mux.ate(len(body))
                else:
                    self.got += body
            else:
                self.received = True
                if kind == RESET:
                    self.reset_with = body
                    self.drop()
                if kind == RESET or self.stopping:
                    self.mux.forget(self)
        elif not self.sent:  # what crossed the end of the stream counts for nothing
            if kind == CREDIT:
                self.may_send += body
                self.mux.wake.set()
            else:
                self.stopped_with = body
                self.cut(body)
        self.changed()


class Mux:
    """A connection, with the calls of iroh's `Connection` that sessions use."""

    def __init__(self, channel, initiator: bool, peer, address: str, alpn: bytes):
        self._channel, self._peer, self._address, self._alpn = channel, peer, address, alpn
        self._ours = 0 if initiator else 1
        self._streams = {}  # those that are not over
        self._opened = {0: 0, 2: 0}  # how many of each kind this side opened, and how many it may
        self._may_open = {0: OPEN, 2: OPEN}
        self._over = {0: 0, 2: 0}  # how many of the other side's are over
        self._room = {0: OPEN, 2: OPEN}  # how many of its may be open at once
        self._told = {0: OPEN, 2: OPEN}
        self._theirs = {0: 0, 2: 0}  # how many it opened
        self._new = {0: asyncio.Queue(), 2: asyncio.Queue()}
        self._may_send, self._may_take, self._eaten = WHOLE, WHOLE, 0
        self._turns, self._words = deque(), deque()
        self.wake, self._reason = asyncio.Event(), None
        self._ended, self._grew = asyncio.Event(), asyncio.Event()
        self._closing = None
        self._last_said = self._last_heard = asyncio.get_running_loop().time()
        # Kept here, as the event loop holds tasks only loosely.
        self._tasks = [asyncio.create_task(work) for work in (self._reads(), self._writes(), self._watches())]

    # --- What a session calls ---

    def remote_id(self):
        return self._peer

    def alpn(self):
        return self._alpn

    def paths(self):
        return [] if self._reason else [SimpleNamespace(remote_addr=self._address, is_ip=True)]

    def watch_path_events(self, _callback):
        """The address never changes: another one takes another connection."""

        async def stop():
            pass

        return SimpleNamespace(stop=stop)

    def set_max_concurrent_uni_streams(self, most):
        self._room[2] = most
        self._tell(2, at_once=True)

    async def open_bi(self):
        return await self._open(0)

    async def open_uni(self):
        return await self._open(2)

    async def _open(self, kind):
        while self._opened[kind] >= self._may_open[kind]:
            self.alive()
            self._grew.clear()
            await self._grew.wait()
        self.alive()
        id = self._opened[kind] << 2 | kind | self._ours
        self._opened[kind] += 1
        stream = self._streams[id] = Stream(self, id, True, kind == 0)
        self._turns.append(stream)
        return stream

    async def accept_bi(self):
        return await self._accept(0)

    async def accept_uni(self):
        return await self._accept(2)

    async def _accept(self, kind):
        stream = await self._new[kind].get()
        if stream is None:
            self._new[kind].put_nowait(None)  # also for the next one who asks
            self.alive()
        stream.accepted = True
        if stream.number not in self._streams:
            self._free(kind)
        return stream

    def close(self, code, _reason=b""):
        if self._closing is None and not self._reason:
            self._closing = code
            self._end(f"closed by this peer: {code}")

    def close_reason(self):
        return self._reason

    async def closed(self):
        await self._ended.wait()
        return self._reason

    # --- What the streams call ---

    def alive(self):
        if self._reason:
            raise Gone(self._reason)

    def say(self, word: bytes):
        self._words.append(word)
        self.wake.set()

    def ate(self, count):
        self._eaten += count
        if self._eaten >= WHOLE // 2:
            self.say(number(CREDIT, ALL, self._eaten))
            self._may_take += self._eaten
            self._eaten = 0

    def forget(self, stream):
        """Once both directions are over. A place for another one is free then."""
        if not (stream.sent and stream.received) or self._streams.pop(stream.number, None) is None:
            return
        # One that nobody took yet still waits in memory, so it keeps its place.
        if stream.number & 1 != self._ours and stream.accepted:
            self._free(stream.number & 2)

    def _free(self, kind):
        self._over[kind] += 1
        self._tell(kind)

    def _tell(self, kind, at_once=False):
        """How many streams the other side may open, counted from the first."""
        most = self._over[kind] + self._room[kind]
        if most > self._told[kind] and (at_once or most - self._told[kind] >= self._room[kind] // 2):
            self._told[kind] = most
            self.say(number(STREAMS, kind, most))

    # --- The channel ---

    def _end(self, reason):
        if self._reason:
            return
        self._reason = reason
        for stream in self._streams.values():
            stream.changed()
        for queue in self._new.values():
            queue.put_nowait(None)
        self._grew.set()
        self._ended.set()
        self.wake.set()

    async def _reads(self):
        frames = Frames()
        try:
            while data := await self._channel.read():
                self._last_heard = asyncio.get_running_loop().time()
                for kind, stream, body in frames.feed(data):
                    if self._reason:
                        return
                    self._take(kind, stream, body)
                    if len(self._words) > WORDS:
                        raise Broken("it asks and does not read")
            self._end("connection lost")
        except Broken as e:
            if not self._reason:
                self._closing = PROTOCOL_ERROR
                self._end(f"closed by this peer: {PROTOCOL_ERROR} {e}")
        except (OSError, EOFError) as e:
            self._end(f"connection lost: {type(e).__name__}")

    def _take(self, kind, id, body):
        if kind == PING:
            return
        if kind == CLOSE:
            return self._end(f"closed by peer: {body}")
        if kind == CREDIT and id == ALL:
            self._may_send += body
            return self.wake.set()
        if kind == STREAMS:
            if id not in (0, 2):
                raise Broken("no such kind of stream")
            self._may_open[id] = max(self._may_open[id], body)
            return self._grew.set()
        if kind == DATA:
            self._may_take -= len(body)
            if self._may_take < 0:
                raise Broken("more than there was room for")
        way, own = id & 2, id & 1 == self._ours
        # The one who only sends on a stream gets no data on it, nor may the other stop or credit it.
        if way and own == (kind in (DATA, FIN, RESET)):
            raise Broken("the wrong way on a one-way stream")
        stream = self._streams.get(id)
        if own and id >> 2 >= self._opened[way]:
            raise Broken("a stream that nobody opened")
        if not own and not stream:
            stream = self._admit(id)
        if stream:
            stream.take(kind, body)
        elif kind in (DATA, FIN, RESET):
            raise Broken("more on a stream that ended")

    def _admit(self, id):
        """A new stream of the other side. None for one that is over."""
        way, index = id & 2, id >> 2
        if index >= self._told[way]:
            raise Broken("more streams than there was room for")
        for new in range(self._theirs[way], index + 1):  # it also opened those before this one
            stream = self._streams[new << 2 | id & 3] = Stream(self, new << 2 | id & 3, not way, True)
            stream.accepted = False
            if not way:
                self._turns.append(stream)
            self._new[way].put_nowait(stream)
        self._theirs[way] = max(self._theirs[way], index + 1)
        return self._streams.get(id)

    def _next(self) -> bytes | None:
        """What to say next: first the short words, then a piece of each stream in turn."""
        if self._words:
            return self._words.popleft()
        for _ in range(len(self._turns)):
            stream = self._turns.popleft()
            if stream.sent:
                continue
            self._turns.append(stream)
            room = min(stream.may_send, self._may_send)
            if stream.out and room:
                part = stream.out.popleft()
                if len(part) > room:
                    stream.out.appendleft(part[room:])
                    part = part[:room]
                stream.waiting -= len(part)
                stream.may_send -= len(part)
                self._may_send -= len(part)
                stream.changed()
                return frame(DATA, stream.number, part)
            if stream.ending and not stream.out:
                stream.sent = True
                stream.changed()
                self.forget(stream)
                return frame(FIN, stream.number)
        return None

    async def _writes(self):
        try:
            while not self._reason:
                self.wake.clear()
                while not self._reason and (word := self._next()):
                    self._last_said = asyncio.get_running_loop().time()
                    await self._channel.write(word)
                if not self._reason:
                    await self.wake.wait()
            if self._closing is not None:
                await self._channel.write(number(CLOSE, 0, self._closing))
        except (OSError, EOFError) as e:
            self._end(f"connection lost: {type(e).__name__}")
        finally:
            with suppress(OSError, EOFError):
                await self._channel.close()
            self._tasks[0].cancel()
            self._tasks[2].cancel()

    async def _watches(self):
        while not self._reason:
            with suppress(TimeoutError):
                async with asyncio.timeout(1):
                    await self._ended.wait()
            now = asyncio.get_running_loop().time()
            if now - self._last_heard >= SILENT:
                self._end("connection lost: timed out")
            elif now - self._last_said >= QUIET:
                self.say(frame(PING, 0))
        await asyncio.sleep(LAST)
        self._channel.abort()  # the other peer does not read: this ends a write that waits for it

    async def finished(self):
        """Once the channel is closed, after `close`."""
        await asyncio.gather(self._tasks[1], return_exceptions=True)
