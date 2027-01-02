"""Exchange one generated file with Android's Quick Share. A trial, not an adapter.

    trial.py make FILE
    trial.py receive --peer-file P --code-file C --expect FILE --out FILE
    trial.py send    --peer-file P --code-file C [--qr-file Q] FILE

P holds the phone's Wi-Fi address. Discovery uses multicast. Use fresh paths for C, Q and the output.
Write the phone's four digits into C when prompted. The trial waits for a match before transferring.
Output names no device and no address.
"""

import argparse
import base64
import hashlib
import os
import random
import secrets
import socket
import string
import sys
import time
from pathlib import Path

# Before the imports: --help works without this folder's own environment.
if __name__ == "__main__" and {"-h", "--help"} & set(sys.argv[1:]):
    print(__doc__)
    sys.exit(0)

from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from quickshare import discover, framing, mdns, receive, send, server
from quickshare.proto import device_to_device_messages_pb2 as d2d_pb2
from quickshare.proto import offline_wire_formats_pb2 as off
from quickshare.proto import securemessage_pb2
from quickshare.proto import wire_format_pb2 as wf
from zeroconf import IPVersion, ServiceBrowser, ServiceInfo, Zeroconf

NAME = "PeerDrop trial"
LIMIT = 64 * 1024 * 1024
WAIT = 180  # seconds for a person or for a device to appear
Kind = off.V1Frame.FrameType
Packet = off.PayloadTransferFrame.PacketType
Payload = off.PayloadTransferFrame.PayloadHeader.PayloadType
Event = off.PayloadTransferFrame.ControlMessage.EventType
LAST = off.PayloadTransferFrame.PayloadChunk.Flags.LAST_CHUNK


class Refused(Exception):
    pass


def say(text: str) -> None:
    print(f"{time.strftime('%H:%M:%S')} {text}", flush=True)


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


class Link:
    """One encrypted connection: checks the order of messages and keeps it alive, which the library does not."""

    def __init__(self, sock: socket.socket, channel) -> None:
        self.sock, self.channel, self.seen, self.parts = sock, channel, 0, {}
        self.alive = time.monotonic()

    def send(self, frame: bytes) -> None:
        framing.send_frame(self.sock, self.channel.encrypt(frame))

    def send_kind(self, kind, **fields) -> None:
        v1 = off.V1Frame(type=kind, **fields)
        self.send(off.OfflineFrame(version=off.OfflineFrame.Version.V1, v1=v1).SerializeToString())

    def tick(self) -> None:
        if time.monotonic() - self.alive > 5:
            self.alive = time.monotonic()
            self.send_kind(Kind.KEEP_ALIVE, keep_alive=off.KeepAliveFrame())

    def _decrypt(self, raw: bytes) -> bytes:
        message = self.channel.decrypt(raw)  # checks the HMAC first
        # The library drops the sequence number. Read it again, so that a replayed message is refused.
        outer, inner, d2d = (
            securemessage_pb2.SecureMessage.FromString(raw),
            securemessage_pb2.HeaderAndBody(),
            d2d_pb2.DeviceToDeviceMessage(),
        )
        inner.ParseFromString(outer.header_and_body)
        d2d.ParseFromString(receive.crypto.aes_cbc_decrypt(self.channel.decrypt_key, inner.header.iv, inner.body))
        self.seen += 1
        if d2d.sequence_number != self.seen:
            raise Refused(f"message {d2d.sequence_number} came where {self.seen} was due")
        return message

    def poll(self, wait: float):
        """The next frame, or None after `wait` seconds. Waits for the first byte only."""
        self.tick()
        self.sock.settimeout(wait)
        try:
            if not self.sock.recv(1, socket.MSG_PEEK):
                raise framing.FrameError("closed")
        except TimeoutError:
            return None
        finally:
            self.sock.settimeout(30)
        frame = off.OfflineFrame.FromString(self._decrypt(framing.recv_frame(self.sock)))
        if frame.v1.type not in (Kind.PAYLOAD_TRANSFER, Kind.KEEP_ALIVE):
            say(f"frame {Kind.Name(frame.v1.type)}")
        if frame.v1.type == Kind.DISCONNECTION:
            raise framing.FrameError("disconnected")
        return frame.v1

    def payload(self, wait: float):
        """("frame", Frame), ("file", transfer), ("control", transfer) or None."""
        v1 = self.poll(wait)
        if v1 is None or v1.type != Kind.PAYLOAD_TRANSFER:
            return None
        move = v1.payload_transfer
        if move.packet_type == Packet.CONTROL:
            say(f"control {Event.Name(move.control_message.event)}")
            return "control", move
        if move.packet_type != Packet.DATA:
            say(f"packet type {move.packet_type}")
            return None
        if move.payload_header.type == Payload.FILE:
            return "file", move
        if move.payload_header.type != Payload.BYTES:
            raise Refused("a payload that is neither a file nor bytes")
        part = self.parts.setdefault(move.payload_header.id, bytearray())
        part += move.payload_chunk.body
        if len(self.parts) > 8 or len(part) > 1024 * 1024:
            raise Refused("too much before the yes")
        if not move.payload_chunk.flags & LAST:
            return None
        frame = wf.Frame.FromString(bytes(self.parts.pop(move.payload_header.id)))
        say(f"message {wf.V1Frame.FrameType.Name(frame.v1.type)}")
        return "frame", frame.v1

    def message(self, kind):
        """The next message of this kind. Any other message but a harmless one ends the trial."""
        end = time.monotonic() + WAIT
        while time.monotonic() < end:
            got = self.payload(1)
            if got and got[0] == "frame":
                if got[1].type == kind:
                    return got[1]
                if got[1].type == wf.V1Frame.FrameType.CANCEL:
                    raise Refused("the phone cancelled")
            elif got and got[0] == "file":
                raise Refused("file bytes before the yes")
        raise Refused("nothing came in time")

    def pair_keys(self) -> None:
        """Both say that they know no certificate of each other, so a person has to compare the PIN."""
        for frame in receive.build_paired_key_encryption_frame():
            self.send(frame)
        self.message(wf.V1Frame.FrameType.PAIRED_KEY_ENCRYPTION)
        for frame in receive.build_paired_key_result_frame():
            self.send(frame)
        self.message(wf.V1Frame.FrameType.PAIRED_KEY_RESULT)

    def same_code(self, pin: str, code_file: Path) -> bool:
        say(f"PIN {pin}: write what the phone shows into the code file")
        end = time.monotonic() + WAIT
        while time.monotonic() < end:
            self.tick()
            if code_file.exists() and (typed := code_file.read_text().strip()):
                code_file.unlink()
                say("PIN equal" if typed == pin else "PIN DIFFERENT")
                return typed == pin
            time.sleep(0.2)
        say("no PIN was given")
        return False


def check_offer(intro, size: int):
    """One file of the expected size and nothing else. Its name is not used."""
    other = [f.name for f, _ in intro.ListFields() if f.name.endswith("_metadata") and f.name != "file_metadata"]
    if other or len(intro.file_metadata) != 1:
        raise Refused(f"wanted one file, got {len(intro.file_metadata)} and {other}")
    offered = intro.file_metadata[0]
    if offered.size != size:
        raise Refused(f"wanted {size} bytes, offered {offered.size}")
    return offered


def take_file(link: Link, offered, out: Path, expect: Path) -> None:
    done = 0
    part = out.with_name(out.name + ".part")
    file = part.open("xb")
    try:
        with file:
            quiet = time.monotonic()
            while True:
                got = link.payload(1)
                if time.monotonic() - quiet > 60:
                    raise Refused("no bytes for a minute")
                if not got:
                    continue
                if got[0] == "control" and got[1].control_message.event in (
                    Event.PAYLOAD_CANCELED,
                    Event.PAYLOAD_ERROR,
                ):
                    raise Refused("the phone cancelled")
                if got[0] != "file":
                    continue
                quiet = time.monotonic()
                header, chunk = got[1].payload_header, got[1].payload_chunk
                if header.id != offered.payload_id or chunk.offset != done or done + len(chunk.body) > offered.size:
                    raise Refused("bytes that were not offered")
                file.write(chunk.body)
                done += len(chunk.body)
                if chunk.flags & LAST:
                    break
        if done != offered.size:
            raise Refused(f"ended after {done} of {offered.size} bytes")
        digest = sha256(part)
        say(f"SHA-256 {digest}")
        if digest != sha256(expect):
            raise Refused("other bytes than expected")
        if os.name == "nt":
            part.rename(out)
        else:
            out.hardlink_to(part)  # Unlike rename on Unix, never replace an existing file.
    finally:
        part.unlink(missing_ok=True)


def finish(link: Link) -> None:
    link.send_kind(Kind.DISCONNECTION, disconnection=off.DisconnectionFrame())


def serve(sock: socket.socket, args) -> None:
    channel, pin = server._run_handshake(sock)
    say("encrypted")
    link = Link(sock, channel)
    link.pair_keys()
    try:
        offered = check_offer(link.message(wf.V1Frame.FrameType.INTRODUCTION).introduction, args.expect.stat().st_size)
        say(f"offered one file of {offered.size} bytes")
        if not link.same_code(pin, args.code_file):
            raise Refused("the PIN was not confirmed")
    except Refused:
        for frame in receive.build_connection_response_frame(False):
            link.send(frame)
        raise
    for frame in receive.build_connection_response_frame(True):
        link.send(frame)
    take_file(link, offered, args.out, args.expect)
    say("RECEIVED, SHA-256 equal")
    try:
        link.send(receive.build_payload_received_ack(offered.payload_id, offered.size))
        finish(link)
    except OSError:
        say("the phone closed the connection first")


def run_receive(args) -> None:
    peer, address = args.peer_file.read_text().strip(), args.address or server.pick_ipv4_address(None)
    listener = socket.create_server((address, args.port))
    endpoint = "".join(secrets.choice(string.ascii_uppercase + string.digits) for _ in range(4)).encode()
    info = ServiceInfo(
        mdns.SERVICE_TYPE,
        f"{mdns.build_service_instance_name(endpoint)}.{mdns.SERVICE_TYPE}",
        server=f"peerdrop-trial-{endpoint.decode().lower()}.local.",
        addresses=[socket.inet_aton(address)],
        port=listener.getsockname()[1],
        properties={"n": mdns.build_endpoint_info_txt_value(NAME, mdns.ShareTargetType.LAPTOP), "IPv4": address},
    )
    zeroconf = None if args.port else Zeroconf(interfaces=[address], ip_version=IPVersion.V4Only)
    try:
        if zeroconf:
            zeroconf.register_service(info)
        say(f'READY: choose "{NAME}" on the phone')
        listener.settimeout(5)
        end = time.monotonic() + WAIT
        while time.monotonic() < end:
            try:
                sock, (source, _) = listener.accept()
            except TimeoutError:
                if zeroconf:
                    zeroconf.update_service(info)  # says it again on the network
                continue
            with sock:
                if source != peer:
                    say("refused a connection from another device")
                    continue
                sock.settimeout(30)
                try:
                    return serve(sock, args)
                except framing.ConnectionClosedImmediately:
                    say("the phone only looked whether this answers")
        raise Refused("no phone connected")
    finally:
        if zeroconf:
            zeroconf.unregister_service(info)
            zeroconf.close()
        listener.close()


def qr_link() -> str:
    """What the sender's QR code says. Opened on the phone, it makes the phone show itself without Bluetooth."""
    key = ec.generate_private_key(ec.SECP256R1()).public_key()
    point = key.public_bytes(Encoding.X962, PublicFormat.CompressedPoint)  # 02 or 03, then X
    return "https://quickshare.google/qrcode#key=" + base64.urlsafe_b64encode(b"\0\0" + point).decode().rstrip("=")


def find(peer: str, address: str) -> int:
    """The port that the phone at `peer` announces. Other devices are only counted."""
    zeroconf = Zeroconf(interfaces=[address], ip_version=IPVersion.V4Only)
    ports, others = [], set()

    def changed(zeroconf, service_type, name, state_change) -> None:
        info = zeroconf.get_service_info(service_type, name, timeout=3000)
        if info and peer in info.parsed_addresses(IPVersion.V4Only):
            raw = discover._web_safe_base64_decode((info.properties.get(b"n") or b"").decode("ascii", "replace"))
            say(f"the phone announces itself, {len(raw)} bytes of endpoint info")
            ports.append(info.port)
        elif info:
            others.add(name)

    browser = ServiceBrowser(zeroconf, mdns.SERVICE_TYPE, handlers=[changed])
    try:
        end = time.monotonic() + WAIT
        while not ports and time.monotonic() < end:
            time.sleep(0.2)
    finally:
        browser.cancel()
        zeroconf.close()
    say(f"other devices seen: {len(others)}")
    if not ports:
        raise Refused("the phone did not announce itself")
    return ports[-1]


def run_send(args) -> None:
    peer, path, size = args.peer_file.read_text().strip(), args.file, args.file.stat().st_size
    if size > LIMIT:
        raise Refused("too large for this trial")
    if args.qr_file:
        with args.qr_file.open("x") as qr:
            qr.write(qr_link())
        say("QR link written")
    say("READY: make the phone visible to everyone")
    port = args.port or find(peer, args.address or server.pick_ipv4_address(None))
    endpoint = "".join(random.choices(string.ascii_uppercase + string.digits, k=4)).encode()
    with socket.create_connection((peer, port), 10) as sock:
        sock.settimeout(30)
        channel, pin = send._run_client_handshake(
            sock, endpoint, mdns.build_endpoint_info(NAME, mdns.ShareTargetType.LAPTOP)
        )
        say("encrypted")
        link = Link(sock, channel)
        link.pair_keys()
        item = send.FileToSend(path, secrets.randbelow(2**62) + 1, 1)
        for frame in send.build_introduction_frame([item]):
            link.send(frame)
        say(f"offered one file of {size} bytes")
        if not link.same_code(pin, args.code_file):
            link.send(receive.build_payload_canceled(item.payload_id))
            raise Refused("the PIN was not confirmed")
        status = link.message(wf.V1Frame.FrameType.RESPONSE).connection_response.status
        say(f"the phone answers {wf.ConnectionResponseFrame.Status.Name(status)}")
        if status != wf.ConnectionResponseFrame.Status.ACCEPT:
            raise Refused("the phone did not accept")
        offset = 0
        with path.open("rb") as file:
            while True:
                body = file.read(send.CHUNK_SIZE)
                link.send(
                    send.build_payload_chunk(
                        item.payload_id, offset, body, total_size=size, file_name=path.name, is_last=not body
                    )
                )
                offset += len(body)
                link.tick()
                if not body:
                    break
        say(f"all {offset} bytes are out, SHA-256 {sha256(path)}")
        received = False
        end = time.monotonic() + 30
        try:
            while time.monotonic() < end and not received:
                got = link.payload(1)
                if got and got[0] == "control":
                    move = got[1]
                    if move.control_message.event != Event.PAYLOAD_RECEIVED_ACK:
                        raise Refused("the phone reports a failure")
                    received = move.payload_header.id == item.payload_id
            finish(link)
        except (framing.FrameError, OSError):
            say("the phone closed the connection")
        say("SENT, the phone confirmed it" if received else "SENT, no confirmation: unconfirmed")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(required=True)
    make = commands.add_parser("make")
    make.add_argument("file", type=Path)
    make.set_defaults(run=lambda a: (a.file.open("xb").write(os.urandom(1_048_577)), say(f"SHA-256 {sha256(a.file)}")))
    for name, run in (("receive", run_receive), ("send", run_send)):
        command = commands.add_parser(name)
        command.add_argument("--peer-file", type=Path, required=True)
        command.add_argument("--code-file", type=Path, required=True)
        command.add_argument("--address", help="this computer's address, if the default route is not the Wi-Fi")
        command.add_argument("--port", type=int, default=0, help="for the test: a fixed port, without discovery")
        command.set_defaults(run=run)
        if name == "receive":
            command.add_argument("--expect", type=Path, required=True)
            command.add_argument("--out", type=Path, required=True)
        else:
            command.add_argument("--qr-file", type=Path)
            command.add_argument("file", type=Path)
    args = parser.parse_args()
    try:
        if hasattr(args, "code_file") and args.code_file.exists(follow_symlinks=False):
            raise FileExistsError
        args.run(args)
    except (Refused, framing.FrameError, OSError) as error:
        # An OSError may hold an address.
        say(f"STOPPED: {error if isinstance(error, Refused) else type(error).__name__}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
