"""`lan-tcp`: TLS 1.3 over TCP on the local network, with the streams of `mux`."""

import asyncio
import ipaddress
import socket
from types import SimpleNamespace

import ifaddr
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from iroh import iroh_ffi as iroh
from OpenSSL import SSL

from ..v2 import frames, route
from . import Gone, identity, race
from .mux import Mux

HANDSHAKE = 20  # seconds
WAITING = 64  # connections that nobody accepted yet


def context(key: Ed25519PrivateKey, server: bool) -> SSL.Context:
    made = SSL.Context(SSL.TLS_SERVER_METHOD if server else SSL.TLS_CLIENT_METHOD)
    made.set_min_proto_version(SSL.TLS1_3_VERSION)
    made.set_session_cache_mode(SSL.SESS_CACHE_OFF)
    made.set_options(SSL.OP_NO_TICKET)
    made.use_privatekey(key)
    made.use_certificate(identity.certificate(key))
    # Any certificate will do: its key is what counts, and TLS proves that the peer holds it.
    made.set_verify(SSL.VERIFY_PEER | SSL.VERIFY_FAIL_IF_NO_PEER_CERT, lambda *_: True)
    if server:
        made.set_alpn_select_callback(
            lambda _, offered: frames.ALPN if frames.ALPN in offered else SSL.NO_OVERLAPPING_PROTOCOLS
        )
    else:
        made.set_alpn_protos([frames.ALPN])
    return made


class Channel:
    """TLS over an asyncio connection."""

    def __init__(self, made: SSL.Context, server: bool, reader, writer, wanted: bytes | None = None):
        """A dialler gives the key that it `wanted`: TLS then ends before it shows its own to another."""
        self._reader, self._writer = reader, writer
        self._tls = SSL.Connection(made, None)
        self._another = False

        def right(_, shown, *__):
            self._another = identity.peer_id(shown.to_cryptography()).to_bytes() != wanted
            return not self._another

        if wanted is not None:
            self._tls.set_verify(SSL.VERIFY_PEER, right)
        self._tls.set_accept_state() if server else self._tls.set_connect_state()

    async def _flush(self):
        while True:
            try:
                self._writer.write(self._tls.bio_read(1 << 16))
            except SSL.WantReadError:
                return await self._writer.drain()

    async def _more(self):
        data = await self._reader.read(1 << 16)
        if not data:
            raise EOFError("the connection ended without a goodbye")
        self._tls.bio_write(data)

    async def shake(self) -> identity.PeerId:
        """The handshake. Returns who is on the other side, or raises a Gone."""
        try:
            async with asyncio.timeout(HANDSHAKE):
                while True:
                    try:
                        self._tls.do_handshake()
                        break
                    except SSL.WantReadError:
                        await self._flush()
                        await self._more()
                await self._flush()
            if self._tls.get_alpn_proto_negotiated() != frames.ALPN:
                raise ValueError("the other peer does not speak /peerdrop/2")
            shown = self._tls.get_peer_certificate(as_cryptography=True)
            return identity.peer_id(shown)
        except (SSL.Error, OSError, EOFError, TimeoutError, ValueError) as e:
            self._writer.transport.abort()
            what = "another peer answers there" if self._another else f"no connection: {type(e).__name__}"
            raise Gone(what) from e
        except asyncio.CancelledError:  # it made room for another one
            self._writer.transport.abort()
            raise

    async def read(self) -> bytes:
        while True:
            try:
                return self._tls.recv(1 << 16)
            except SSL.WantReadError:
                await self._more()
            except SSL.ZeroReturnError:
                return b""
            except SSL.Error as e:
                raise EOFError("broken TLS") from e

    async def write(self, data):
        try:
            self._tls.sendall(data)
        except SSL.Error as e:
            raise EOFError("broken TLS") from e
        await self._flush()

    async def close(self):
        try:
            self._tls.shutdown()
            await self._flush()
        except (SSL.Error, OSError):
            pass
        self._writer.close()

    def abort(self):
        self._writer.transport.abort()


def attached(ip) -> bool:
    """Whether `ip` is on a network of this device.

    shortcut: ifaddr does not say what is a tunnel, so a VPN with private addresses looks local.
    """
    own = [a for adapter in ifaddr.get_adapters() for a in adapter.ips]
    nets = (f"{a.ip if isinstance(a.ip, str) else a.ip[0]}/{a.network_prefix}" for a in own)
    return ip.is_loopback or any(ip in ipaddress.ip_interface(net).network for net in nets)


def is_local(address) -> bool:
    if route.kind(address, True) != "lan_direct":
        return False
    ip = ipaddress.ip_address(address.rpartition(":")[0].strip("[]").partition("%")[0])
    return attached(getattr(ip, "ipv4_mapped", None) or ip)


def _named(address) -> str:
    host, port = address[0].partition("%")[0], address[1]
    return f"[{host}]:{port}" if ":" in host else f"{host}:{port}"


class Endpoint:
    """Listens and dials, with the calls of iroh's `Endpoint` that `Peer` uses."""

    binding = "lan-tcp"

    def __init__(self, key: Ed25519PrivateKey):
        self._id = identity.PeerId(identity.raw(key.public_key()))
        self._context = {server: context(key, server) for server in (True, False)}
        self._server: asyncio.Server
        self._arrived = asyncio.Queue(WAITING)
        self._open = set()

    @classmethod
    async def bind(cls, secret: bytes, address="127.0.0.1", port=0) -> "Endpoint":
        """`address` is one of this device on the local network."""
        self = cls(Ed25519PrivateKey.from_private_bytes(secret))
        self._server = await asyncio.start_server(self._arrives, address, port)
        return self

    def id(self):
        return self._id

    def bound_sockets(self):
        return [_named(s.getsockname()) for s in self._server.sockets]

    def addr(self):
        return SimpleNamespace(direct_addresses=self.bound_sockets)

    async def connect(self, addr, _alpn) -> Mux:
        """To the first address that answers with the key that `addr` names."""
        wanted = addr.id().to_bytes()

        async def dial(address):
            host, _, port = address.rpartition(":")
            async with asyncio.timeout(HANDSHAKE):
                reader, writer = await asyncio.open_connection(host.strip("[]"), int(port))
            channel = Channel(self._context[False], False, reader, writer, wanted)
            try:
                peer = await channel.shake()
                # The callback hides our key. Who is there must not depend on how OpenSSL calls it.
                if peer.to_bytes() != wanted:
                    raise Gone("another peer answers there")
            except BaseException:
                writer.transport.abort()
                raise
            return self._made(channel, True, peer, writer)

        return await race(dial, filter(is_local, addr.direct_addresses()))

    def _made(self, channel, initiator, peer, writer):
        writer.get_extra_info("socket").setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        made = Mux(channel, initiator, peer, _named(writer.get_extra_info("peername")), frames.ALPN)
        self._open = {m for m in self._open if not m.close_reason()} | {made}
        return made

    def _arrives(self, reader, writer):
        if not is_local(_named(writer.get_extra_info("peername"))) or self._arrived.full():
            return writer.transport.abort()

        async def remote_addr():
            return iroh.IncomingAddr.IP(_named(writer.get_extra_info("peername")))

        async def refuse():
            writer.transport.abort()

        async def shake():
            channel = Channel(self._context[True], True, reader, writer)
            return self._made(channel, False, await channel.shake(), writer)

        async def accept():
            return SimpleNamespace(connect=shake)

        self._arrived.put_nowait(SimpleNamespace(accept=accept, refuse=refuse, remote_addr=remote_addr))

    async def accept_next(self):
        return await self._arrived.get()

    async def close(self):
        self._server.close()
        for made in self._open:
            made.close(0)
        await asyncio.gather(*(m.finished() for m in self._open))
        self._arrived = asyncio.Queue(1)
        self._arrived.put_nowait(None)
