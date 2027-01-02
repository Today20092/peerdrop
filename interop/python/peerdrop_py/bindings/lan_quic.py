"""`lan-quic`: QUIC on the local network, with aioquic.

shortcut: a peer to test against, not one to depend on. aioquic asks a client for its certificate
only behind a switch "for test purposes only". Take another library before anybody relies on this.
"""

import asyncio
import ssl
from contextlib import suppress
from types import SimpleNamespace

from aioquic.asyncio.protocol import QuicConnectionProtocol
from aioquic.asyncio.server import QuicServer
from aioquic.quic import events
from aioquic.quic.configuration import QuicConfiguration
from aioquic.quic.connection import QuicConnection
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from iroh import iroh_ffi as iroh

from ..v2 import frames
from . import Gone, identity, race
from .lan_tcp import HANDSHAKE, WAITING, _named, is_local

BUFFER = 1 << 20  # bytes of a stream that wait here before `write_all` does
MOST = 1 << 16
# Seconds that sends get to leave before their socket closes. On Windows, closing a socket during a send
# drops what waits behind it, and Pythons without the fix for gh-156698 then never let the socket go.
FLUSH = 0.1
IDLE, KEEP_ALIVE = 30, 10  # seconds: a person may take minutes to answer (§2.2)
OVER = "the stream was cut off"


class Stream:
    """Both directions of one stream, with the calls of iroh's streams."""

    def __init__(self, conn, id, sends, receives):
        self.conn, self.number = conn, id
        self.got, self.received, self.reset_with = bytearray(), not receives, None
        self.sent, self.stopped_with, self.stopping = not sends, None, False

    def send(self):
        return self

    def recv(self):
        return self

    async def id(self) -> str:
        side = "server" if self.number & 1 else "client"
        way = "unidirectional" if self.number & 2 else "bidirectional"
        return f"{side} {way} stream {self.number >> 2}"

    def _writable(self):
        self.conn.alive()
        if self.sent:
            raise Gone("this side of the stream is over")

    async def write_all(self, data):
        for at in range(0, len(data), MOST):
            self._writable()
            self.conn.quic.send_stream_data(self.number, bytes(data[at : at + MOST]))
            self.conn.transmit()
            while self.conn.unsent(self.number) > BUFFER:
                await self.conn.change()
                self._writable()

    async def finish(self):
        self._writable()
        self.sent = True
        self.conn.quic.send_stream_data(self.number, b"", end_stream=True)
        self.conn.transmit()

    async def reset(self, code):
        if not self.sent:
            self.cut(code)

    def cut(self, code):
        self.sent = True
        self.conn.quic.reset_stream(self.number, code)
        self.conn.transmit()

    async def stopped(self):
        while self.stopped_with is None and (not self.sent or self.conn.unsent(self.number)):
            self.conn.alive()
            await self.conn.change()
        return self.stopped_with

    async def read(self, most) -> bytes:
        while not self.got:
            if self.reset_with is not None or self.stopping:
                raise Gone(OVER)
            if self.received:
                return b""
            self.conn.alive()
            await self.conn.change()
        part = bytes(self.got[:most])
        del self.got[:most]
        return part

    async def received_reset(self):
        while self.reset_with is None and not self.received:
            self.conn.alive()
            await self.conn.change()
        return self.reset_with

    async def stop(self, code):
        if self.stopping:
            return
        self.stopping = True
        self.got.clear()
        if not self.received:
            with suppress(ValueError):  # aioquic refuses one that just ended
                self.conn.quic.stop_stream(self.number, code)
            self.conn.transmit()


class Connection(QuicConnectionProtocol):
    """With the calls of iroh's `Connection` that sessions use."""

    def __init__(self, quic: QuicConnection, stream_handler=None, *, arrives=None, ends=None):
        super().__init__(quic, stream_handler)
        self.quic, self._arrives, self._ends = quic, arrives, ends
        self._streams, self._moved = {}, asyncio.Event()
        self._new = {0: asyncio.Queue(), 2: asyncio.Queue()}
        self._opened = {0: 0, 2: 0}
        self._reason, self._peer, self._ready = None, None, asyncio.Event()
        self._ended = asyncio.Event()
        self._next_ping: asyncio.TimerHandle | None = None
        self._ours = 0 if quic.configuration.is_client else 1
        if self._ours:
            start = quic._initialize

            def initialize(cid):
                start(cid)
                quic.tls._request_client_certificate = True

            quic._initialize = initialize  # ty: ignore[invalid-assignment]

    # --- What aioquic calls ---

    def datagram_received(self, data, addr):
        self._address = addr
        super().datagram_received(data, addr)
        self._changed()  # what was acknowledged makes room to write

    def _keep_alive(self):
        if not self._reason:
            self.quic.send_ping(0)
            self._next_ping = self._loop.call_later(KEEP_ALIVE, self._keep_alive)
            self.transmit()

    def _changed(self):
        self._moved.set()
        self._moved = asyncio.Event()

    def quic_event_received(self, event):
        match event:
            case events.HandshakeCompleted():
                shown = event.peer_certificates or [None]
                try:
                    self._peer = identity.peer_id(shown[0])
                except ValueError as e:
                    self._reason = str(e)
                    super().close()
                self._ready.set()
                self._keep_alive()
                if self._arrives and self._peer:
                    self._arrives(self)
            case events.StreamDataReceived():
                if stream := self._stream(event.stream_id):
                    if not stream.stopping:
                        stream.got += event.data
                    stream.received |= event.end_stream
            case events.StreamReset():
                if stream := self._stream(event.stream_id):
                    stream.received, stream.reset_with = True, event.error_code
                    stream.got.clear()
            case events.StopSendingReceived():
                if stream := self._stream(event.stream_id):
                    stream.sent, stream.stopped_with = True, event.error_code  # aioquic answers it
            case events.ConnectionTerminated():
                if self._next_ping:
                    self._next_ping.cancel()
                by = "peer" if event.frame_type is None else "transport"
                self._reason = self._reason or f"closed by {by}: {event.error_code}"
                self._ready.set()
                self._ended.set()
                for queue in self._new.values():
                    queue.put_nowait(None)
                if self._ends:
                    self._ends(self)
        self._changed()

    def _stream(self, id):
        if self._peer is None:
            return None
        if id not in self._streams and id & 1 != self._ours:
            stream = self._streams[id] = Stream(self, id, not id & 2, True)
            self._new[id & 2].put_nowait(stream)
        return self._streams.get(id)

    def unsent(self, id) -> int:
        stream = self.quic._streams.get(id)
        return len(stream.sender._buffer) if stream else 0

    async def change(self):
        await self._moved.wait()

    def alive(self):
        if self._reason:
            raise Gone(self._reason)

    # --- What a session calls ---

    async def ready(self):
        try:
            async with asyncio.timeout(HANDSHAKE):
                await self._ready.wait()
        except TimeoutError as e:
            raise Gone("no connection: nobody answered") from e
        self.alive()

    def remote_id(self):
        return self._peer

    def alpn(self):
        return frames.ALPN

    def paths(self):
        return [] if self._reason else [SimpleNamespace(remote_addr=_named(self._address), is_ip=True)]

    def watch_path_events(self, _callback):
        async def stop():
            pass

        return SimpleNamespace(stop=stop)

    def set_max_concurrent_uni_streams(self, _most):
        """aioquic starts with 128 and gives a place back for each one that ends."""

    async def open_bi(self):
        return self._open(0)

    async def open_uni(self):
        return self._open(2)

    def _open(self, kind):
        self.alive()
        id = self._opened[kind] << 2 | kind | self._ours
        self._opened[kind] += 1
        self.quic.send_stream_data(id, b"")  # aioquic takes a lower id for over once a later one spoke
        stream = self._streams[id] = Stream(self, id, True, not kind)
        return stream

    async def accept_bi(self):
        return await self._accept(0)

    async def accept_uni(self):
        return await self._accept(2)

    async def _accept(self, kind):
        stream = await self._new[kind].get()
        if stream is None:
            self._new[kind].put_nowait(None)
            self.alive()
        return stream

    def close(self, code=0, _reason=b""):  # ty: ignore[lost-keyword-for-regular-parameter]
        if not self._reason:
            if self._next_ping:
                self._next_ping.cancel()
            self._reason = f"closed by this peer: {code}"
            self._ready.set()
            self.quic.close(error_code=code)
            self.transmit()
            self._changed()

    def close_reason(self):
        return self._reason

    async def closed(self):
        await self._ended.wait()
        return self._reason


class Endpoint:
    """Listens and dials, as `lan_tcp.Endpoint` does."""

    binding = "lan-quic"

    def __init__(self, key: Ed25519PrivateKey):
        self._key, self._id = key, identity.PeerId(identity.raw(key.public_key()))
        self._server: QuicServer
        self._transport: asyncio.DatagramTransport
        self._arrived = asyncio.Queue(WAITING)
        self._dialled = set()  # connections this endpoint dialled, each on a socket of its own
        self._closing = False

    def _configuration(self, client: bool) -> QuicConfiguration:
        return QuicConfiguration(
            is_client=client,
            alpn_protocols=[frames.ALPN.decode()],
            certificate=identity.certificate(self._key),
            private_key=self._key,
            verify_mode=ssl.CERT_NONE,  # any certificate will do: its key is what counts
            idle_timeout=IDLE,
        )

    @classmethod
    async def bind(cls, secret: bytes, address="127.0.0.1", port=0) -> "Endpoint":
        self = cls(Ed25519PrivateKey.from_private_bytes(secret))
        loop = asyncio.get_running_loop()

        def protocol(quic, stream_handler=None):
            return Connection(quic, stream_handler, arrives=self._arrives)

        self._transport, self._server = await loop.create_datagram_endpoint(
            lambda: QuicServer(configuration=self._configuration(False), create_protocol=protocol), (address, port)
        )
        return self

    def id(self):
        return self._id

    def bound_sockets(self):
        return [_named(self._transport.get_extra_info("sockname"))]

    def addr(self):
        return SimpleNamespace(direct_addresses=self.bound_sockets)

    async def connect(self, addr, _alpn) -> Connection:
        wanted = addr.id().to_bytes()

        async def dial(address):
            host, _, port = address.rpartition(":")
            quic = QuicConnection(configuration=self._configuration(True))
            to = (host.strip("[]"), int(port))
            loop = asyncio.get_running_loop()
            transport, conn = await loop.create_datagram_endpoint(
                lambda: Connection(quic, ends=self._ended), remote_addr=to
            )
            if self._closing:
                transport.close()
                raise Gone("endpoint closed")
            conn._address = to
            self._dialled.add(conn)  # closing the endpoint must also stop a handshake
            try:
                conn.connect(to)
                await conn.ready()
                if conn.remote_id().to_bytes() != wanted:
                    raise Gone("another peer answers there")
            except BaseException:
                conn.close(0)
                self._ended(conn)
                raise
            return conn

        return await race(dial, filter(is_local, addr.direct_addresses()))

    def _ended(self, conn):
        """A dialled connection is over, after its closing period: its socket goes with it."""
        self._dialled.discard(conn)
        asyncio.get_running_loop().call_later(FLUSH, conn._transport.abort)

    def _arrives(self, conn):
        if self._closing or not is_local(_named(conn._address)) or self._arrived.full():
            return conn.close(0)

        async def remote_addr():
            return iroh.IncomingAddr.IP(_named(conn._address))

        async def refuse():
            conn.close(0)

        async def ready():
            return conn

        async def accept():
            return SimpleNamespace(connect=ready)

        self._arrived.put_nowait(SimpleNamespace(accept=accept, refuse=refuse, remote_addr=remote_addr))

    async def accept_next(self):
        return await self._arrived.get()

    async def close(self):
        self._closing = True
        dialled = set(self._dialled)
        for conn in dialled.union(self._server._protocols.values()):
            conn.close(0)
        try:
            await asyncio.sleep(FLUSH)  # each CONNECTION_CLOSE goes out before its socket closes
        finally:
            for conn in dialled:
                conn._transport.abort()
            self._dialled.clear()
            self._server.close()
            self._transport.abort()  # a send that failed can leave others waiting, and `close` waits for them
        await asyncio.sleep(0)  # the loop closes them on its next turn
        self._arrived = asyncio.Queue(1)
        self._arrived.put_nowait(None)
