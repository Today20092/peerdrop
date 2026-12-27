"""direct.py - Tiny direct transport lab. It neither imports nor starts an iroh endpoint.

sh interop/studies/isolated.sh direct
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import socket
import ssl
import threading
import subprocess
from time import perf_counter

from lab import certificate, check_lab, child, context, show_help

if __name__ == "__main__":
    show_help(__doc__)

from blake3 import blake3
from peerdrop_py.v2 import frames, hello, messages
from peerdrop_py.v2.data import Header


def vectors(transfer="t", data=bytes(range(256)) * 32, *, persistent=False):
    prefix = "" if transfer == "t" else "back-"
    item = {"id": "i", "kind": "file", "path": "sample.bin", "size": len(data)}
    features = ["multi_transfer"] if persistent else []
    greeting = dict(type="hello", protocol=2, limits=hello.OURS, capabilities=features, route_policy="direct_only")
    offer = dict(type="offer", transfer_id=transfer, items=[item])
    accept = dict(type="accept", transfer_id=transfer, items=[{"id": "i"}])
    result = dict(type="complete", transfer_id=transfer, items=[{"id": "i", "status": "received"}])
    for message in (greeting, offer, accept, result):
        wire = frames.encode(message, frames.GREETING)
        assert messages.decode(wire[4:], frames.GREETING) == message
        Path(prefix + str(message["type"])).write_bytes(wire)
    Path(prefix + "data").write_bytes(Header(transfer, "i", 0, len(data)).encode() + data + blake3(data).digest())


def quic(test):
    def probe(side):
        return child(side, test, program="./quic", stdout=subprocess.PIPE, stdin=subprocess.DEVNULL)

    start = perf_counter()
    with probe("listen") as server:
        assert server.stdout.readline() == b"ready\n"
        with probe("dial") as client:
            if test in ("client-key", "server-key", "alpn", "missing-client"):
                refusing = client if test == "server-key" else server
                assert refusing.wait(timeout=5) == 2
                expected = {"alpn": b"wrong-alpn", "missing-client": b"no-client-certificate"}
                assert refusing.stdout.readline().strip() == expected.get(test, b"wrong-key")
            else:
                assert server.wait(timeout=5) == client.wait(timeout=5) == 0
            print("quic", test, "ok", round(1000 * (perf_counter() - start), 1), "ms", flush=True)


def tcp(client, server, mismatch=False):
    """Bound the sender, withhold TCP reads, then drain exactly the accepted bytes."""
    ready = threading.Event()
    resume = threading.Event()
    block = b"a" * 4096
    marker = Path("hello").read_bytes()

    def connected(sock, expected):
        assert sock.getpeercert(binary_form=True) == expected
        return sock.selected_alpn_protocol() == "/peerdrop/2"

    def receive(listener):
        raw, _ = listener.accept()
        raw.settimeout(4)
        ctx = context(True, server[0], client[1])
        ctx.set_alpn_protocols(["/peerdrop/2"])
        with ctx.wrap_socket(raw, server_side=True) as sock:
            if mismatch:
                assert not connected(sock, client[1])
                return b""
            assert connected(sock, client[1])
            ready.set()
            assert resume.wait(4)
            received = bytearray()
            while len(received) < 264 * 1024:
                chunk = sock.recv(8192)
                assert chunk
                received.extend(chunk)
                if received.endswith(marker):
                    break
            return bytes(received)

    with socket.socket() as listener:
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 8192)
        listener.settimeout(4)
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        with ThreadPoolExecutor(max_workers=1) as pool:
            future = pool.submit(receive, listener)
            ctx = context(False, client[0], server[1])
            ctx.set_alpn_protocols(["/peerdrop/1" if mismatch else "/peerdrop/2"])
            with socket.create_connection(listener.getsockname(), timeout=4) as raw:
                raw.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 8192)
                with ctx.wrap_socket(raw, server_hostname="127.0.0.1") as sender:
                    if mismatch:
                        assert not connected(sender, server[1]) and future.result() == b""
                        print("tcp alpn refused before hello")
                        return
                    assert connected(sender, server[1]) and ready.wait(4)
                    sender.setblocking(False)
                    sent = 0
                    try:
                        while sent < 256 * 1024:
                            sent += sender.send(block)
                    except ssl.SSLWantWriteError:
                        resume.set()
                    else:
                        raise AssertionError("did not observe backpressure")
                    # OpenSSL requires the exact pending write to be retried.
                    sender.settimeout(4)
                    sender.sendall(block)
                    sender.sendall(marker)
                    got = future.result(timeout=5)
                    assert got == b"a" * (sent + len(block)) + marker
                    print("tcp backpressure before control", sent + len(block), "bytes")


def compile_probe():
    assert "iroh" not in sys.modules
    subprocess.run(
        ["gcc", "-std=c11", "-Wall", "-Wextra", "-Werror", "/study/quic.c", "-o", "quic", "-lssl", "-lcrypto"],
        check=True,
    )
    print("probe bytes", Path("quic").stat().st_size, flush=True)


if __name__ == "__main__":
    check_lab()
    client, server, _ = (certificate(Path(n), "ed25519") for n in ("client", "server", "other"))
    vectors()
    compile_probe()
    for case in ("push", "streams", "client-key", "server-key", "missing-client", "alpn", "length", "reset", "stop"):
        quic(case)
    tcp(client, server)
    tcp(client, server, mismatch=True)
    print(ssl.OPENSSL_VERSION)
