"""wormhole_corrupt.py - Change one byte of a Wormhole transfer on its way through the relay, inside isolated.sh.

STUDY_VENV="$lab/env" sh interop/studies/isolated.sh wormhole_corrupt "$lab/wormhole-rs"
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

from datetime import datetime, timezone
from hashlib import sha256
import json
from pathlib import Path
import socket
from subprocess import DEVNULL, PIPE, STDOUT
from threading import Thread

from lab import child
from wormhole import service
from wormhole_helper import check, CLIENT, receiver, sender, wait_for
from wormhole_stop import drain

DATA = bytes(range(256)) * 4096
AT = 500_000  # far into the file, after every handshake


class Relay:
    """Stands before the relay on port 4001, and changes the byte at `AT` of a long stream."""

    def __init__(self):
        self.changed = 0
        self.server = socket.create_server(("127.0.0.1", 4001))
        Thread(target=self.accept, daemon=True).start()

    def accept(self):
        while True:
            near = self.server.accept()[0]
            far = socket.create_connection(("127.0.0.1", 4002))
            # Change what a program sends, once. What the relay sends on stays as it is.
            Thread(target=self.copy, args=(near, far, True), daemon=True).start()
            Thread(target=self.copy, args=(far, near, False), daemon=True).start()

    def copy(self, source, target, change):
        seen = 0
        try:
            while data := bytearray(source.recv(65536)):
                if change and seen <= AT < seen + len(data):
                    data[AT - seen] ^= 1
                    self.changed += 1
                seen += len(data)
                target.sendall(data)
            target.shutdown(socket.SHUT_WR)
        except OSError:
            pass


def trial(relay, to):
    to_rust = to == "rust"
    before = relay.changed
    origin, folder = Path(to, "source"), Path(to, "destination")
    origin.mkdir(parents=True)
    folder.mkdir()
    (origin / "sample.bin").write_bytes(DATA)
    send = sender(to_rust)
    with child(*send[1:], "sample.bin", program=send[0], cwd=origin, stdin=DEVNULL, stdout=PIPE, stderr=STDOUT) as out:
        code = wait_for(out.stdout.fileno(), rb"code is: ([0-9]+-[a-z]+-[a-z]+)[^a-z]").group(1)
        Thread(target=drain, args=(out.stdout.fileno(),), daemon=True).start()
        receiving = receiver(code, folder, to_rust, "sample.bin", True, False)
        sending = out.wait(timeout=20)
    assert relay.changed == before + 1
    saved = folder / "sample.bin"
    assert not saved.is_file() or saved.read_bytes() != DATA
    return {
        "to": to,
        "receiver_failed": receiving != 0,
        "sender_failed": sending != 0,
        "left": sorted("final-name" if p.name == "sample.bin" else "other-name" for p in folder.iterdir()),
    }


def run():
    check()
    with service("wormhole-mailbox", 4000), service("transitrelay", 4002):
        relay = Relay()
        rows = [trial(relay, to) for to in ("rust", "python")]
    report = {
        "format": "peerdrop-wormhole-corrupt/1",
        "observed": datetime.now(timezone.utc).date().isoformat(),
        "scope": "linux-loopback-relay",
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
