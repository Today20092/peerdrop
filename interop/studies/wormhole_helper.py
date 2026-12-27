"""wormhole_helper.py - Pinned, disposable Wormhole peers. No public rendezvous, command-line codes or raw logs.

STUDY_VENV="$lab/env" sh interop/studies/isolated.sh wormhole "$lab/wormhole-rs"
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

from importlib.metadata import version
import json
import os
from pathlib import Path
import re
import select
import stat
from subprocess import PIPE, DEVNULL, STDOUT
import tarfile
import termios
import time
import zipfile

if __name__ == "__main__":
    sys.path.insert(0, "/study")
    sys.path.insert(1, "/packages")

from lab import check_binary, check_lab, child

CLIENT = "e6e2df6f5a541692bc0e7a1b6eed3e8e54f6f6cc17fac18dd91ed20076cf60be"
MAILBOX = "ws://127.0.0.1:4000/v1"
RUST = ("--rendezvous-server", MAILBOX, "--relay-server", "tcp://127.0.0.1:4001", "--force-relay", "--no-color")
PYTHON = (sys.executable, "-B", "/wormhole", "--relay-url", MAILBOX, "--transit-helper", "tcp:127.0.0.1:4001")
SAMPLE = {"sample.bin": bytes(range(256)) * 16}
FOLDER = {"bundle/a": b"first", "bundle/sub/b": bytes(range(256)) * 4}

# One instrumented receiver case. End the disposable Python process after the
# destination rename but before its reply. The pinned Rust sender is unchanged.
DROP_RECEIPT = """
import os
from unittest.mock import patch
from wormhole.cli.cli import wormhole
from wormhole.cli.cmd_receive import Receiver
with patch.object(Receiver, "_close_transit", lambda *_: os._exit(81)):
    wormhole()
"""


def check():
    check_lab()
    check_binary("/rs", CLIENT)
    for name, release in (
        ("magic-wormhole", "0.25.0"),
        ("magic-wormhole-mailbox-server", "0.8.0"),
        ("magic-wormhole-transit-relay", "0.5.0"),
    ):
        if version(name) != release:
            raise RuntimeError("use the pinned study packages")


def wait_for(fd, pattern):
    deadline = time.monotonic() + 7
    pending = b""
    while time.monotonic() < deadline:
        if select.select([fd], [], [], 0.1)[0]:
            data = os.read(fd, 2048)
            if not data:
                break
            pending = (pending + data)[-8192:]
            if found := re.search(pattern, pending):
                return found
    raise TimeoutError("expected prompt missing")


def receiver(code, folder, to_rust, expected, approve, drop_receipt):
    offer = re.escape(expected.encode("ascii"))
    if to_rust:
        master, slave = os.openpty()
        try:
            termios.tcsetwinsize(slave, (42, 140))
            with child("receive", *RUST, program="/rs", cwd=folder, stdin=slave, stdout=slave, stderr=slave) as proc:
                wait_for(master, b"Wormhole Code")
                os.write(master, code + b"\r")
                wait_for(master, rb"Receive file '" + offer + rb"' \(")
                os.write(master, b"y\r" if approve else b"n\r")
                return proc.wait(timeout=10)
        finally:
            os.close(master)
            os.close(slave)
    launch = ("-B", "-c", DROP_RECEIPT, *PYTHON[3:]) if drop_receipt else PYTHON[1:]
    args = (*launch, "receive", "--hide-progress", "--no-listen")
    with child(*args, program=PYTHON[0], cwd=folder, stdin=PIPE, stdout=PIPE, stderr=STDOUT) as proc:
        assert proc.stdin and proc.stdout
        wait_for(proc.stdout.fileno(), b"Enter receive wormhole code")
        proc.stdin.write(code + b"\n")
        proc.stdin.flush()
        wait_for(proc.stdout.fileno(), rb"into: '" + offer + rb"'\s+ok\? \(Y/n\)")
        response, _ = proc.communicate(b"y\n" if approve else b"n\n", timeout=10)
        if not approve:
            assert b"transfer rejected" in response
        return proc.returncode


def sender(to_rust):
    if to_rust:
        return (*PYTHON, "send", "--hide-progress", "--no-qr", "--no-listen")
    return ("/rs", "send", *RUST, "--no-qr")


def exchange(root, data, to_rust, *, approve=True, drop_receipt=False):
    origin, dest = root / "source", root / "destination"
    dest.mkdir(parents=True)
    for name, part in data.items():
        path = origin / name
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as source:
            source.write(part)
    name = "sample.bin" if len(data) == 1 else "bundle"
    command = sender(to_rust)
    with child(*command[1:], name, program=command[0], cwd=origin, stdin=DEVNULL, stdout=PIPE, stderr=STDOUT) as proc:
        assert proc.stdout
        # Copy only the sender's generated words into the paired process's private input.
        code = wait_for(proc.stdout.fileno(), rb"code is: ([0-9]+-[a-z]+-[a-z]+)[^a-z]").group(1)
        expected = name if len(data) == 1 else ("bundle.zip" if to_rust else "bundle.tar")
        status = receiver(code, dest, to_rust, expected, approve, drop_receipt)
        proc.communicate(timeout=8)
        if drop_receipt:
            assert status == 81 and proc.returncode != 0
        elif approve:
            assert status == 0 and proc.returncode == 0
        else:
            # The Rust receiver can successfully reject. Its exit alone says nothing.
            assert status == (0 if to_rust else 1) and proc.returncode != 0 and not list(dest.iterdir())
    return dest


def verify(dest, expected, to_rust):
    """Only compare the known two small files. No extraction of foreign paths."""
    entries = list(dest.iterdir())
    assert len(entries) == 1 and stat.S_ISREG(entries[0].lstat().st_mode)
    if len(expected) == 1:
        assert entries == [dest / "sample.bin"]
        assert (dest / "sample.bin").stat().st_size == len(expected["sample.bin"])
        present = {"sample.bin": (dest / "sample.bin").read_bytes()}
        assert present == expected
        return "file", present
    path = dest / ("bundle.zip" if to_rust else "bundle.tar")
    assert entries == [path] and path.stat().st_size <= 65536
    present = {}
    if to_rust:
        with zipfile.ZipFile(path) as archive:
            for entry in archive.infolist():
                name = "bundle/" + entry.filename
                kind = stat.S_IFMT(entry.external_attr >> 16)
                if entry.is_dir():
                    assert kind in (0, stat.S_IFDIR) and name == "bundle/sub/"
                    continue
                assert kind in (0, stat.S_IFREG)
                assert name in expected and name not in present and entry.file_size == len(expected[name])
                with archive.open(entry) as stream:
                    present[name] = stream.read(1025)
    else:
        with tarfile.open(path, "r:") as archive:
            for member in archive:
                if member.isdir():
                    assert member.name in ("bundle", "bundle/sub")
                    continue
                assert member.isfile() and member.name in expected and member.name not in present
                assert member.size == len(expected[member.name])
                stream = archive.extractfile(member)
                assert stream
                with stream:
                    present[member.name] = stream.read(1025)
    assert present == expected
    return ("zip" if to_rust else "tar"), present


def run():
    os.chdir("/tmp/lab")
    os.environ.update(
        HOME="/tmp/lab", PATH="/usr/bin:/bin", PYTHONPATH="/packages:/", LC_ALL="C.UTF-8", TOKIO_WORKER_THREADS="1"
    )
    check()
    req = json.loads(sys.stdin.buffer.readline(1025))
    assert req["v"] == 1 and req["op"] in ("upload", "fetch")
    upload = req["op"] == "upload"
    items = req["items"]
    case = Path("case").read_text("ascii")
    assert case in ("file", "folder", "decline", "cancel", "lost", "corrupt", "missing-ack")
    root = Path(req["op"] + "-" + case)
    data = FOLDER if case == "folder" else SAMPLE
    if upload:
        (item,) = items
        assert item["slot"] == 0 and item["size"] == sum(map(len, data.values()))
        with os.fdopen(item["fd"], "rb") as stream:
            supplied = {name: stream.read(len(part)) for name, part in data.items()}
            assert supplied == data and not stream.read(1)
        data = supplied
    if case == "cancel":
        # End our waiting sender before attaching a receiver. No code escapes this pipe.
        root.mkdir()
        (root / "sample.bin").write_bytes(data["sample.bin"])
        cmd = sender(upload)
        with child(
            *cmd[1:], "sample.bin", program=cmd[0], cwd=root, stdin=DEVNULL, stdout=PIPE, stderr=STDOUT
        ) as waiting:
            assert waiting.stdout
            wait_for(waiting.stdout.fileno(), b"code is:")
            assert waiting.poll() is None
        assert waiting.returncode is not None
        (root / "stopped").touch()
        return "cancelled"
    destination = exchange(root, data, upload, approve=case != "decline", drop_receipt=case == "missing-ack")
    if case == "decline":
        return "declined"
    _, verified = verify(destination, data, upload)
    if not upload and case != "missing-ack":
        for slot, (name, item) in enumerate(zip(data, items, strict=True)):
            content = verified[name]
            assert slot == item["slot"] and len(content) == item["size"]
            # Test a faulty handoff after the real receiver finished, before the host commits.
            if case == "corrupt":
                content = bytes([content[0] ^ 1]) + content[1:]
            with os.fdopen(item["fd"], "wb") as stream:
                stream.write(content)
    (root / "completed").touch()
    if case in ("lost", "missing-ack"):
        return None
    return "acknowledged" if upload else "received"


if __name__ == "__main__":
    state = run()
    if state:
        print(json.dumps({"v": 1, "state": state}))
