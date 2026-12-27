"""wormhole_stop.py - Stop a Wormhole transfer in the middle, from either end or the host, inside isolated.sh.

STUDY_VENV="$lab/env" sh interop/studies/isolated.sh wormhole_stop "$lab/wormhole-rs"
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
import signal
from subprocess import DEVNULL, PIPE, STDOUT
import termios
from threading import Thread
import time

from lab import child
from wormhole import service, trials
from wormhole_helper import check, CLIENT, PYTHON, RUST, SAMPLE, sender, wait_for

SIZE = 400_000_000  # sparse, and far more than arrives before the stop
UNDER_WAY = 1_000_000

# A helper that moves the big file and never answers. In the case "crash" it dies on the way.
HELPER = b"""import os, sys
from pathlib import Path
sys.path[:0] = ["/study", "/packages"]
os.chdir("/tmp/lab")
os.environ.update(
    HOME="/tmp/lab", PATH="/usr/bin:/bin", PYTHONPATH="/packages:/", LC_ALL="C.UTF-8", TOKIO_WORKER_THREADS="1"
)
from wormhole_stop import trial
root = Path(Path("case").read_text("ascii"))
trial(root, *root.name.split("-"))
"""


def drain(fd):
    """A program that shows its progress must not wait for a reader."""
    try:
        while os.read(fd, 65536):
            pass
    except OSError:
        pass


def held(folder):
    return {path.name: path.stat().st_size for path in folder.iterdir()}


def under_way(folder):
    return folder.exists() and sum(held(folder).values()) >= UNDER_WAY


def stop(proc, other, folder):
    """Presses Ctrl-C on one program once the file is under way. Returns both exit codes."""
    deadline = time.monotonic() + 15
    while not under_way(folder):
        assert proc.poll() is None and other.poll() is None and time.monotonic() < deadline
        time.sleep(0.001)
    proc.send_signal(signal.SIGINT)
    return proc.wait(timeout=10), other.wait(timeout=40)


def running():
    """Counts the Wormhole programs that still run."""
    count = 0
    for path in Path("/proc").glob("[0-9]*/cmdline"):
        try:
            words = path.read_bytes().split(b"\0")
        except OSError:
            continue
        # The sandbox names the same paths.
        count += words[0] != b"bwrap" and (b"/rs" in words or b"/wormhole" in words)
    return count


def through_host(to, stops):
    """The host stops, or the helper dies, once the file is under way. The item is only a small stand-in."""
    manifest = {
        "v": 1,
        "version": "trial-1",
        "operation": "upload" if to == "rust" else "fetch",
        "protocol": "magic-wormhole-classic",
        "release": "0.25.0",
        "target": "rust-0.8.1",
        "route": "loopback-relay",
        "identity": "code-holder",
        "evidence": "foreign-ack" if to == "rust" else "checked-bytes",
    }
    package = trials.install(Path("helper"), manifest, HELPER)
    root = Path(f"{to}-{stops}")
    Path("case").write_text(root.name, "ascii")
    folder = root / "destination"

    def stopped():
        if stops != "host" or not under_way(folder):
            return False
        assert running() >= 2
        return True

    outcome, data = trials.adapter.transfer(
        [package],
        package.pin,
        trials.policy(manifest),
        [trials.item(SAMPLE["sample.bin"], to == "rust")],
        consent=True,
        stopped=stopped,
        timeout=25,
    )
    assert not data
    time.sleep(1)  # far longer than a killed program needs to go
    left = held(folder)
    assert UNDER_WAY <= sum(left.values())
    time.sleep(1)
    return {
        "to": to,
        "stops": stops,
        "outcome": outcome,
        "still_running": running(),
        "still_grows": held(folder) != left,
        "complete": SIZE in left.values(),
    }


def trial(root, to, stops):
    to_rust = to == "rust"
    origin, folder = root / "source", root / "destination"
    origin.mkdir(parents=True)
    folder.mkdir()
    with (origin / "sample.bin").open("xb") as source:
        source.truncate(SIZE)
    send = sender(to_rust)
    master, slave = os.openpty()
    termios.tcsetwinsize(slave, (42, 140))
    if to_rust:
        receive, io = ("/rs", "receive", *RUST), dict(stdin=slave, stdout=slave, stderr=slave)
    else:
        receive = (*PYTHON, "receive", "--hide-progress", "--no-listen")
        io = dict(stdin=PIPE, stdout=PIPE, stderr=STDOUT)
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
            if stops == "host":
                into.wait()
            if stops == "crash":
                while not under_way(folder):
                    time.sleep(0.001)
                os._exit(1)
            pair = (out, into) if stops == "sender" else (into, out)
            stopped, other = stop(*pair, folder)
    left = held(folder)
    assert all(size < SIZE for size in left.values())
    return {
        "to": to,
        "stops": stops,
        "stopped_exit": stopped,
        "other_exit": other,
        "left": sorted("final-name" if name == "sample.bin" else "other-name" for name in left),
    }


def run():
    check()
    with service("wormhole-mailbox", 4000), service("transitrelay", 4001):
        rows = [
            trial(Path(f"{to}-{stops}"), to, stops) for to in ("rust", "python") for stops in ("sender", "receiver")
        ]
        hosted = [through_host(to, stops) for to in ("rust", "python") for stops in ("host", "crash")]
    report = {
        "format": "peerdrop-wormhole-stop/1",
        "observed": datetime.now(timezone.utc).date().isoformat(),
        "scope": "linux-loopback-relay",
        "python": sys.version.split()[0],
        "python_release": "0.25.0",
        "rust_release": "0.8.1",
        "rust_sha256": CLIENT,
        "driver_sha256": sha256(Path(__file__).read_bytes()).hexdigest(),
        "adapter_host_sha256": sha256(Path(trials.adapter.__file__).read_bytes()).hexdigest(),
        "observations": rows,
        "through_host": hosted,
    }
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    run()
