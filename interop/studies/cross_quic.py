"""cross_quic.py - Two scripted transfers on one loopback QUIC session. Optional aioquic client, OpenSSL server.

STUDY_VENV="$work/peer" sh interop/studies/isolated.sh cross_quic
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

import asyncio
from pathlib import Path
import ssl
import subprocess
from time import perf_counter

from lab import certificate, check_lab, child, show_help

if __name__ == "__main__":
    show_help(__doc__)

import aioquic
from aioquic.asyncio import QuicConnectionProtocol, connect
from aioquic.quic.configuration import QuicConfiguration
from aioquic.quic.events import HandshakeCompleted
from blake3 import blake3
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
from cryptography.hazmat.primitives.serialization import Encoding
from peerdrop_py.rules import read_file_body
from peerdrop_py.v2 import frames, hello, messages
from peerdrop_py.v2.data import Header, read_header

from direct import compile_probe, vectors

FORWARD = bytes(range(256)) * 32
BACK = bytes(reversed(range(256))) * 16 + b"!"
ALPN = frames.ALPN.decode("ascii")


class Client(QuicConnectionProtocol):
    handshake: HandshakeCompleted

    def quic_event_received(self, event):
        if isinstance(event, HandshakeCompleted):
            self.handshake = event
        super().quic_event_received(event)


async def hear(reader, limits):
    raw = await frames.read_frame(reader.read, lambda: limits.lists)
    return messages.decode(raw, limits)


async def exchange(configuration, expected):
    incoming = asyncio.Queue(maxsize=2)

    def opened(reader, writer):
        incoming.put_nowait((reader, writer))

    async with connect(
        "127.0.0.1", 41323, configuration=configuration, create_protocol=Client, stream_handler=opened
    ) as peer:
        assert isinstance(peer, Client)
        hs = peer.handshake
        assert hs.alpn_protocol == ALPN and not hs.session_resumed and not hs.early_data_accepted
        leaf = hs.peer_certificates[0]
        assert isinstance(leaf.public_key(), Ed25519PublicKey) and leaf.public_bytes(Encoding.DER) == expected
        control, host = await peer.create_stream()
        assert host.get_extra_info("stream_id") == 0
        ours = dict(
            type="hello", protocol=2, limits=hello.OURS, capabilities=["multi_transfer"], route_policy="direct_only"
        )
        host.write(frames.encode(ours, frames.GREETING))
        theirs = await hear(control, frames.GREETING)
        assert theirs == ours
        limits = hello.frame_limits(hello.effective(hello.OURS, theirs["limits"]))

        reader, writer = await peer.create_stream()
        assert writer.get_extra_info("stream_id") == 4
        item = dict(id="i", kind="file", path="sample.bin", size=len(FORWARD))
        writer.write(frames.encode(dict(type="offer", transfer_id="t", items=[item]), limits))
        assert await hear(reader, limits) == dict(type="accept", transfer_id="t", items=[{"id": "i"}])
        _, sending = await peer.create_stream(is_unidirectional=True)
        assert sending.get_extra_info("stream_id") == 2
        sending.write(Header("t", "i", 0, len(FORWARD)).encode())
        sending.write(FORWARD)
        sending.write(blake3(FORWARD).digest())
        sending.write_eof()
        result = await hear(reader, limits)
        assert result == dict(type="complete", transfer_id="t", items=[dict(id="i", status="received")])
        writer.write_eof()
        assert await reader.read(1) == b""

        # The other opener uses an independent sequence. Accept only this generated file.
        reader, writer = await incoming.get()
        assert writer.get_extra_info("stream_id") == 1
        offer = await hear(reader, limits)
        assert offer == dict(type="offer", transfer_id="u", items=[item | {"size": len(BACK)}])
        writer.write(frames.encode(dict(type="accept", transfer_id="u", items=[{"id": "i"}]), limits))
        receiving, direction = await incoming.get()
        assert direction.get_extra_info("stream_id") == 3
        header = await read_header(receiving.read)
        assert header == Header("u", "i", 0, len(BACK))
        staged = bytearray()
        await read_file_body(receiving.read, header.body_len, offer["items"][0], 0, blake3(), staged.extend)
        assert staged == BACK
        reply = dict(type="complete", transfer_id="u", items=[dict(id="i", status="received")])
        writer.write(frames.encode(reply, limits))
        writer.write_eof()
        assert await reader.read(1) == b"" and incoming.empty()
        host.write_eof()
        assert await control.read(1) == b""
        await peer.ping()  # let the server observe stream 0's FIN before the connection close


if __name__ == "__main__":
    check_lab()
    identity, _ = certificate(Path("client"), "ed25519")
    _, server = certificate(Path("server"), "ed25519")
    vectors(persistent=True)
    vectors("u", BACK, persistent=True)
    compile_probe()
    config = QuicConfiguration(
        is_client=True,
        alpn_protocols=[ALPN],
        verify_mode=ssl.CERT_REQUIRED,
        cafile="server/public.pem",
        idle_timeout=5,
        max_data=131072,
        max_stream_data=65536,
    )
    config.load_cert_chain(str(identity))
    start = perf_counter()
    with child("listen", "persistent", program="./quic", stdout=subprocess.PIPE) as listener:
        assert listener.stdout and listener.stdout.readline() == b"ready\n"
        asyncio.run(asyncio.wait_for(exchange(config, server), timeout=8))
        assert listener.wait(timeout=5) == 0
    print(
        "aioquic",
        aioquic.__version__,
        "received in each direction",
        len(FORWARD),
        len(BACK),
        "bytes",
        round(1000 * (perf_counter() - start), 1),
        "ms",
    )
