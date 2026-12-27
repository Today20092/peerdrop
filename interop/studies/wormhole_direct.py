"""wormhole_direct.py - See what crosses the relay when a Wormhole transfer should be direct, inside isolated.sh.

STUDY_VENV="$lab/env" sh interop/studies/isolated.sh wormhole_direct "$lab/wormhole-rs"
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

from datetime import datetime, timezone
from hashlib import sha256
import json
import os
from pathlib import Path
import socket
from subprocess import DEVNULL, PIPE, STDOUT, TimeoutExpired
import termios
from threading import Thread

from lab import child
from wormhole import service
from wormhole_helper import check, CLIENT, MAILBOX, PYTHON, wait_for
from wormhole_stop import drain

DATA = bytes(range(256)) * 4096
RELAY = "tcp://127.0.0.1:4001"
# Which programs were told to use no relay.
DIRECT = {"nobody": (), "rust": ("rust",), "python": ("python",), "both": ("rust", "python")}


class Counter:
    """Stands before the relay on port 4001, and counts what goes through it."""

    def __init__(self):
        self.connections = self.bytes = 0
        self.server = socket.create_server(("127.0.0.1", 4001))
        Thread(target=self.accept, daemon=True).start()

    def accept(self):
        while True:
            near = self.server.accept()[0]
            self.connections += 1
            far = socket.create_connection(("127.0.0.1", 4002))
            for pair in ((near, far), (far, near)):
                Thread(target=self.copy, args=pair, daemon=True).start()

    def copy(self, source, target):
        try:
            while data := source.recv(65536):
                self.bytes += len(data)
                target.sendall(data)
            target.shutdown(socket.SHUT_WR)
        except OSError:
            pass


def trial(relay, to, direct, path):
    """`path` says if a direct connection is possible. Only the Python program can be reached here."""
    before = relay.connections, relay.bytes
    to_rust = to == "rust"
    root = Path(f"{to}-{direct}-{path}")
    origin, folder = root / "source", root / "destination"
    origin.mkdir(parents=True)
    folder.mkdir()
    (origin / "sample.bin").write_bytes(DATA)
    rust = ["--rendezvous-server", MAILBOX, "--relay-server", RELAY, "--no-color"]
    if "rust" in DIRECT[direct]:
        rust.append("--force-direct")
    # The Python program has no such switch. An empty relay is the nearest thing.
    python = (*PYTHON[:-1], "" if "python" in DIRECT[direct] else PYTHON[-1])
    listen = ("--hide-progress", "--listen" if path else "--no-listen")
    master, slave = os.openpty()
    termios.tcsetwinsize(slave, (42, 140))
    if to_rust:
        send = (*python, "send", "--no-qr", *listen)
        receive, io = ("/rs", "receive", *rust), dict(stdin=slave, stdout=slave, stderr=slave)
    else:
        send = ("/rs", "send", "--no-qr", *rust)
        receive, io = (*python, "receive", *listen), dict(stdin=PIPE, stdout=PIPE, stderr=STDOUT)
    with child(*send[1:], "sample.bin", program=send[0], cwd=origin, stdin=DEVNULL, stdout=PIPE, stderr=STDOUT) as out:
        code = wait_for(out.stdout.fileno(), rb"code is: ([0-9]+-[a-z]+-[a-z]+)[^a-z]").group(1)
        Thread(target=drain, args=(out.stdout.fileno(),), daemon=True).start()
        with child(*receive[1:], program=receive[0], cwd=folder, **io) as into:
            read, write = (master, master) if to_rust else (into.stdout.fileno(), into.stdin.fileno())
            end = b"\r" if to_rust else b"\n"
            wait_for(read, b"Wormhole Code" if to_rust else b"Enter receive wormhole code")
            os.write(write, code + end)
            wait_for(read, rb"Receive file '" if to_rust else rb"ok\? \(Y/n\)")
            os.write(write, b"y" + end)
            Thread(target=drain, args=(read,), daemon=True).start()
            try:
                ended = into.wait(timeout=6) == 0 and out.wait(timeout=6) == 0
            except TimeoutExpired:
                ended = False
    saved = folder / "sample.bin"
    arrived = ended and saved.is_file() and saved.read_bytes() == DATA
    return {
        "to": to,
        "told_direct": direct,
        "direct_path": path,
        "arrived": arrived,
        "relay_contacted": relay.connections > before[0],
        "file_crossed_relay": relay.bytes - before[1] >= len(DATA),
    }


def run():
    check()
    with service("wormhole-mailbox", 4000), service("transitrelay", 4002):
        relay = Counter()
        rows = [trial(relay, to, who, path) for to in ("rust", "python") for who in DIRECT for path in (True, False)]
    report = {
        "format": "peerdrop-wormhole-direct/1",
        "observed": datetime.now(timezone.utc).date().isoformat(),
        "scope": "linux-loopback",
        "python": sys.version.split()[0],
        "python_release": "0.25.0",
        "rust_release": "0.8.1",
        "rust_sha256": CLIENT,
        "driver_sha256": sha256(Path(__file__).read_bytes()).hexdigest(),
        "observations": rows,
    }
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    run()
