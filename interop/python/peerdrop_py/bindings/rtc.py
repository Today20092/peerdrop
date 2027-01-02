"""`rtc`: a WebRTC data channel, so that a browser reaches this peer without a relay (rtc-binding.md).

The streams are those of `mux`. Two signed codes bring the devices together, by any way that carries text.
"""

import asyncio
import base64
import hashlib
import ipaddress
import json
import re
from collections.abc import Awaitable, Callable
from types import SimpleNamespace
from typing import NamedTuple

import aioice.ice
from aiortc import RTCConfiguration, RTCPeerConnection, RTCSessionDescription
from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
from iroh import iroh_ffi as iroh

from ..v2 import frames, route
from . import Gone, identity
from .lan_tcp import _named
from .mux import HEAD, MOST, Mux

DOMAIN = b"peerdrop/rtc/v1\0"
START = "pdrtc1."
LONGEST = 8192  # characters of a code
CANDIDATES = 16
CONNECT = 60  # seconds, for the other device to bring the answer back as well
GOODBYE = 2
FULL = 1 << 20  # bytes that may wait in the channel
FAR = 26 << 24  # how much less a VPN counts than the local network, where strangers may offer (§9.1)
WAITING = 8  # connections that are being made


class BadCode(ValueError):
    """Not a code, or one for somebody else."""


class Opened(NamedTuple):
    fields: dict
    hash: str  # of what was signed


def _code(key: Ed25519PrivateKey, fields: dict) -> tuple[str, str]:
    payload = json.dumps(fields, separators=(",", ":")).encode()
    parts = [base64.urlsafe_b64encode(p).rstrip(b"=").decode() for p in (payload, key.sign(DOMAIN + payload))]
    return START + ".".join(parts), hashlib.sha256(payload).hexdigest()


def _text(pattern):
    return lambda v: isinstance(v, str) and re.fullmatch(pattern, v, re.ASCII) is not None


def _whole(low, high):
    return lambda v: type(v) is int and low <= v <= high


def _host(value) -> bool:
    if _text(r"[0-9a-f-]{36}\.local")(value):  # the name that a browser gives its own address
        return True
    try:
        return isinstance(value, str) and "%" not in value and bool(ipaddress.ip_address(value))
    except ValueError:
        return False


def _candidate(value) -> bool:
    checks = {
        "ip": _host,
        "port": _whole(1, 65535),
        "priority": _whole(1, 2**32 - 1),
        "type": lambda v: v in ("host", "srflx"),
    }
    return isinstance(value, dict) and all(check(value.get(name)) for name, check in checks.items())


FIELDS = {
    "v": _whole(1, 1),
    "kind": lambda v: v in ("offer", "answer"),
    "from": _text("[0-9a-f]{64}"),
    "to": _text("[0-9a-f]{64}"),
    "ufrag": _text("[A-Za-z0-9+/]{4,256}"),
    "pwd": _text("[A-Za-z0-9+/]{22,256}"),
    "fingerprint": _text("[0-9a-f]{64}"),
    "candidates": lambda v: isinstance(v, list) and 1 <= len(v) <= CANDIDATES and all(map(_candidate, v)),
}


def open_code(code: str, kind: str, to: str) -> Opened:
    """What a code says, once its signature and every field are checked."""
    try:
        if len(code) > LONGEST or not (code := code.strip()).startswith(START):
            raise ValueError
        payload, mark = (
            base64.b64decode(p + "=" * (-len(p) % 4), b"-_", validate=True) for p in code[len(START) :].split(".")
        )
        fields = json.loads(payload)
        if not isinstance(fields, dict) or not all(check(fields.get(name)) for name, check in FIELDS.items()):
            raise ValueError
        Ed25519PublicKey.from_public_bytes(bytes.fromhex(fields["from"])).verify(mark, DOMAIN + payload)
    except (ValueError, RecursionError, InvalidSignature) as e:
        raise BadCode("this is no code of the other device") from e
    if fields["kind"] != kind or fields["to"] != to:
        raise BadCode("this code is for somebody else")
    return Opened(fields, hashlib.sha256(payload).hexdigest())


def _description(fields) -> RTCSessionDescription:
    """Never text of the other device as it came: only fields that were checked."""
    digest = fields["fingerprint"].upper()
    lines = [
        *("v=0", "o=- 1 1 IN IP4 127.0.0.1", "s=-", "t=0 0", "a=group:BUNDLE 0"),
        *("m=application 9 UDP/DTLS/SCTP webrtc-datachannel", "c=IN IP4 0.0.0.0", "a=mid:0"),
        *(f"a=ice-ufrag:{fields['ufrag']}", f"a=ice-pwd:{fields['pwd']}"),
        "a=fingerprint:sha-256 " + ":".join(digest[i : i + 2] for i in range(0, 64, 2)),
        "a=setup:" + ("actpass" if fields["kind"] == "offer" else "active"),
        *("a=sctp-port:5000", "a=max-message-size:65536"),
        # Without the end of candidates, ICE goes on until CONNECT. The other device often shows its address only by
        # its first packet, and a person may take a while to bring the answer.
        *(
            f"a=candidate:{i} 1 udp {c['priority']} {c['ip']} {c['port']} typ {c['type']}"
            for i, c in enumerate(fields["candidates"], 1)
        ),
    ]
    return RTCSessionDescription("\r\n".join(lines) + "\r\n", fields["kind"])


class Channel:
    """The data channel, as `Mux` wants it."""

    def __init__(self):
        # No server of any kind: only addresses of the two devices themselves.
        self.pc = RTCPeerConnection(RTCConfiguration(iceServers=[]))
        self._dc = self.pc.createDataChannel("peerdrop", negotiated=True, id=0)
        self._dc.bufferedAmountLowThreshold = FULL // 2
        self._got, self._moved, self._over = asyncio.Queue(), asyncio.Event(), False
        self._closing = None
        self._dc.on("message", self._arrives)
        self._dc.on("bufferedamountlow", self._moved.set)
        for event in ("open", "close"):
            self._dc.on(event, self._changes)
        self.pc.on("connectionstatechange", self._changes)
        self.pc.on("datachannel", lambda _: self._arrives(None))

    def _arrives(self, data):
        # Text, a message that is too long and a second channel are no frame either: the kind 255 ends the connection.
        fits = isinstance(data, bytes) and len(data) <= HEAD.size + MOST
        self._got.put_nowait(data if fits else b"\xff" * HEAD.size)

    def _changes(self):
        if self._dc.readyState == "closed" or self.pc.connectionState in ("failed", "closed"):
            self._over = True
            self._got.put_nowait(b"")
        self._moved.set()

    async def _until(self, ready: Callable[[], bool]):
        while not ready():
            if self._over:
                raise EOFError("the connection ended")
            self._moved.clear()
            await self._moved.wait()

    async def fields(self) -> dict:
        """What this device tells the other one."""
        await self.pc.setLocalDescription(
            await (self.pc.createAnswer() if self.pc.remoteDescription else self.pc.createOffer())
        )
        sdp = self.pc.localDescription.sdp
        value = {name: re.search(rf"^a={name}(.*?)\r?$", sdp, re.M) for name in ("ice-ufrag:", "ice-pwd:")}
        print_ = re.search(r"^a=fingerprint:sha-256 (\S+)", sdp, re.M)
        found = re.findall(r"^a=candidate:\S+ 1 udp (\d+) (\S+) (\d+) typ (host)", sdp, re.M)
        if not found or not print_:
            raise Gone("this device found no way to the network")
        return {
            **{name[4:-1]: match[1] for name, match in value.items() if match},
            "fingerprint": print_[1].replace(":", "").lower(),
            "candidates": [
                {
                    "ip": ip,
                    "port": int(port),
                    "priority": int(priority) - (0 if route.kind(_named((ip, port)), True) == "lan_direct" else FAR),
                    "type": kind,
                }
                for priority, ip, port, kind in found[:CANDIDATES]
            ],
        }

    async def opened(self):
        async with asyncio.timeout(CONNECT):
            await self._until(lambda: self._dc.readyState == "open")

    def addresses(self) -> list[str]:
        """Of the other device, from the pair that ICE uses now."""
        assert self.pc.sctp
        ice: aioice.ice.Connection = self.pc.sctp.transport.transport._connection
        return [_named(pair.remote_addr) for pair in ice._nominated.values()]

    async def read(self) -> bytes:
        return await self._got.get()

    async def write(self, data):
        await self._until(lambda: self._dc.bufferedAmount < FULL)
        if self._dc.readyState != "open":
            raise EOFError("the channel is closed")
        self._dc.send(data)

    async def close(self):
        if self._dc.readyState == "open":
            self._dc.close()  # sends what waits first
            try:
                async with asyncio.timeout(GOODBYE):
                    await self._until(lambda: False)
            except (TimeoutError, EOFError):
                pass
        await self.pc.close()

    def abort(self):
        self._over = True
        self._moved.set()
        self._closing = asyncio.ensure_future(self.pc.close())


class Connection(Mux):
    """Streams over a channel whose way through the network may change."""

    def paths(self):
        found = [] if self.close_reason() else self._channel.addresses()
        return [SimpleNamespace(remote_addr=address, is_ip=True) for address in found]


class Started(NamedTuple):
    """An attempt to connect. Bring `code` to the other device, and its answer into `finish`. Else `cancel` it."""

    code: str
    finish: Callable[[str], Awaitable[Mux]]
    cancel: Callable[[], Awaitable[None]]


class Endpoint:
    """Makes connections out of codes, and has the calls of iroh's `Endpoint` that `Peer` uses."""

    binding = "rtc"

    def __init__(self, secret: bytes, signal=None):
        """`signal(peer_id, code)` brings an offer to that peer and returns the answer. Only `connect` needs it."""
        self._key = Ed25519PrivateKey.from_private_bytes(secret)
        self._id = identity.PeerId(identity.raw(self._key.public_key()))
        self._signal = signal
        self._arrived = asyncio.Queue(WAITING)
        self._open: set[Mux] = set()
        self._pending: set[Channel] = set()

    def id(self):
        return self._id

    def bound_sockets(self):
        return []  # each connection has its own

    def addr(self):
        return SimpleNamespace(direct_addresses=self.bound_sockets)

    async def _made(self, channel: Channel, initiator: bool, peer: str) -> Mux:
        try:
            await channel.opened()
        except (EOFError, TimeoutError) as e:
            await channel.pc.close()
            raise Gone("the devices found no direct way to each other") from e
        finally:
            self._pending.discard(channel)
        made = Connection(channel, initiator, identity.PeerId(bytes.fromhex(peer)), "", frames.ALPN)
        self._open = {m for m in self._open if not m.close_reason()} | {made}
        return made

    async def offer(self, to: str) -> Started:
        """Starts a connection to the peer `to`."""
        channel = Channel()
        self._pending.add(channel)

        async def cancel():
            self._pending.discard(channel)
            await channel.pc.close()

        try:
            fields = await channel.fields()
        except BaseException:
            await cancel()
            raise
        code, digest = _code(self._key, {"v": 1, "kind": "offer", "from": str(self._id), "to": to, **fields})

        async def finish(answer: str) -> Mux:
            theirs = open_code(answer, "answer", str(self._id)).fields
            if theirs["from"] != to or theirs.get("offer") != digest:
                raise BadCode("this answers something else")
            await channel.pc.setRemoteDescription(_description(theirs))
            return await self._made(channel, True, to)

        return Started(code, finish, cancel)

    async def answer(self, code: str) -> str:
        """The answer to a code. `accept_next` then has the connection."""
        theirs = open_code(code, "offer", str(self._id))
        if self._arrived.full() or len(self._pending) >= WAITING:
            raise Gone("too many devices connect at once")
        channel = Channel()
        self._pending.add(channel)
        try:
            await channel.pc.setRemoteDescription(_description(theirs.fields))
            mine = {
                "v": 1,
                "kind": "answer",
                "from": str(self._id),
                "to": theirs.fields["from"],
                "offer": theirs.hash,
                **await channel.fields(),
            }
        except BaseException:
            self._pending.discard(channel)
            await channel.pc.close()
            raise
        making = asyncio.create_task(self._made(channel, False, theirs.fields["from"]))
        making.add_done_callback(self._arrives)
        return _code(self._key, mine)[0]

    def _arrives(self, making: asyncio.Task):
        if making.cancelled() or making.exception():
            return

        async def remote_addr():
            paths = making.result().paths()
            return iroh.IncomingAddr.IP(paths[0].remote_addr if paths else "")

        async def refuse():
            making.result().close(0)

        async def connect():
            return making.result()

        async def accept():
            return SimpleNamespace(connect=connect)

        try:
            self._arrived.put_nowait(SimpleNamespace(accept=accept, refuse=refuse, remote_addr=remote_addr))
        except asyncio.QueueFull:
            making.result().close(0)

    async def accept_next(self):
        return await self._arrived.get()

    async def connect(self, addr, _alpn) -> Mux:
        if not self._signal:
            raise Gone("nobody brings the code to the other device")
        to = str(addr.id())
        started = await self.offer(to)
        try:
            return await started.finish(await self._signal(to, started.code))
        except BaseException as e:
            await started.cancel()
            if isinstance(e, BadCode):
                raise Gone(str(e)) from e
            raise

    async def close(self):
        for made in self._open:
            made.close(0)
        await asyncio.gather(*(m.finished() for m in self._open), *(c.pc.close() for c in self._pending))
        self._arrived = asyncio.Queue(1)
        self._arrived.put_nowait(None)
