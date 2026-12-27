"""Draft local adapter host. Generated items only. Requires a trusted POSIX test directory."""

from contextlib import ExitStack
from dataclasses import dataclass
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import selectors
import signal
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic

FRAME = 1024
MAX_ITEM = 64 * 1024
FIELDS = {"protocol", "release", "version", "operation", "route", "identity", "evidence", "target"}


def unique(pairs):
    result = dict(pairs)
    if len(pairs) != len(result):
        raise ValueError("duplicate field")
    return result


def line(raw):
    if len(raw) > FRAME or raw.count(b"\n") != 1 or not raw.endswith(b"\n"):
        raise ValueError("bad frame")
    record = json.loads(raw.decode("utf-8"), object_pairs_hook=unique)
    if not isinstance(record, dict) or type(record.get("v")) is not int or record["v"] != 1:
        raise ValueError("unsupported envelope")
    return record


def package_id(manifest, script):
    return sha256(manifest + b"\0" + script).hexdigest()


@dataclass(frozen=True)
class Installation:
    # The owner supplies this directory and digest out of band, never through a peer or link.
    folder: Path
    pin: str

    def read(self):
        with (self.folder / "manifest.json").open("rb") as manifest, (self.folder / "helper.py").open("rb") as program:
            raw = manifest.read(FRAME + 1)
            source = program.read(MAX_ITEM + 1)
        if not source or len(source) > MAX_ITEM or self.pin != package_id(raw, source):
            raise ValueError("package changed")
        info = line(raw)
        if set(info) != FIELDS | {"v"} or info["operation"] not in ("upload", "fetch"):
            raise ValueError("unsupported manifest")
        for key in FIELDS:
            if not isinstance(info[key], str) or not re.fullmatch("[a-z0-9][a-z0-9._-]{0,62}", info[key]):
                raise ValueError("invalid descriptor")
        return info, source


def catalog(approved):
    """Read only local approvals. Listing never starts a helper."""
    result = {}
    for package in approved:
        try:
            result[package.pin] = package.read()[0]
        except (OSError, ValueError, RecursionError):
            continue
    return result


@dataclass(frozen=True)
class Item:
    size: int
    digest: str
    source: bytes | None = None

    def matches(self, data):
        return len(data) == self.size and sha256(data).hexdigest() == self.digest


def consume(child, outputs, deadline, stopped):
    """Drain a bounded reply and at most two write-only item pipes concurrently."""
    if not child.stdout:
        raise ValueError("missing reply pipe")

    def wait_slice():
        left = deadline - monotonic()
        if left <= 0 or stopped():
            raise TimeoutError
        return min(left, 0.05)

    buffers: dict[int | str, bytearray] = {}
    with selectors.DefaultSelector() as ready:
        for key, stream, limit in [("reply", child.stdout, FRAME), *outputs]:
            buffers[key] = bytearray()
            ready.register(stream, selectors.EVENT_READ, (key, limit))
        while ready.get_map():
            for watch, _ in ready.select(wait_slice()):
                key, limit = watch.data
                data = os.read(watch.fd, min(8192, limit - len(buffers[key]) + 1))
                if not data:
                    ready.unregister(watch.fd)
                buffers[key].extend(data)
                if len(buffers[key]) > limit:
                    raise ValueError("too many bytes")
    # A helper can close every pipe and keep running. Until its clean exit
    # we still need to honour cancellation and the original deadline.
    while True:
        try:
            code = child.wait(timeout=wait_slice())
            break
        except subprocess.TimeoutExpired:
            continue
    if code != 0 or stopped() or monotonic() >= deadline:
        raise ValueError("helper failed")
    return line(bytes(buffers.pop("reply"))), buffers


def exchange(source, operation, items, deadline, stopped):
    with TemporaryDirectory() as work, ExitStack() as stack:
        # Execute the verified snapshot. A replacement needs a new approval.
        script = Path(work) / "helper.py"
        script.write_bytes(source)
        streams, outputs, handles = [], [], []
        for slot, item in enumerate(items):
            if operation == "upload":
                path = Path(work) / str(slot)
                path.write_bytes(item.source)
                handle = stack.enter_context(path.open("rb"))
                path.unlink()
            else:
                reader, writer = os.pipe()
                stream = stack.enter_context(os.fdopen(reader, "rb"))
                handle = stack.enter_context(os.fdopen(writer, "wb"))
                outputs.append((slot, stream, item.size))
            # A launcher may have closed any of stdin, stdout or stderr. Popen
            # redirects all three, so keep every item outside those numbers.
            while handle.fileno() < 3:
                handles.append(handle)
                handle = stack.enter_context(os.fdopen(os.dup(handle.fileno()), handle.mode))
            streams.append({"slot": slot, "fd": handle.fileno(), "size": item.size})
            handles.append(handle)
        request = json.dumps({"v": 1, "op": operation, "items": streams}).encode() + b"\n"
        with subprocess.Popen(
            [sys.executable, "-I", "-B", script],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            cwd=work,
            env={},
            pass_fds=tuple(item["fd"] for item in streams),
            start_new_session=True,
        ) as child:
            try:
                for handle in handles:
                    handle.close()
                if child.stdin is None:
                    raise ValueError("missing request pipe")
                child.stdin.write(request)
                child.stdin.close()
                return consume(child, outputs, deadline, stopped)
            finally:
                if child.poll() is None:
                    try:
                        os.killpg(child.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass


def transfer(approved, selection, requirements, items, *, consent, stopped=lambda: False, timeout=5):
    """Return local evidence and checked bytes. Only the caller can commit a destination."""
    deadline = monotonic() + timeout
    package = next((p for p in approved if p.pin == selection), None)
    if not package:
        return "unavailable", ()
    try:
        info, source = package.read()
    except (OSError, ValueError, RecursionError):
        return "unavailable", ()
    required = {key: info[key] for key in ("operation", "target", "route", "identity", "evidence")}
    if requirements != required or info["evidence"] == "saved":
        return "unsupported", ()
    if consent is not True:
        return "declined", ()
    upload = info["operation"] == "upload"
    if not (1 <= len(items) <= (1 if upload else 2)):
        return "unsupported", ()
    for item in items:
        if not 0 <= item.size <= MAX_ITEM or (item.source is not None) != upload:
            return "unsupported", ()
        if item.source is not None and not item.matches(item.source):
            return "changed", ()
    if monotonic() >= deadline or stopped():
        return "cancelled", ()
    try:
        reply, data = exchange(source, info["operation"], items, deadline, stopped)
        if set(reply) == {"v", "state"}:
            state = reply["state"]
            if state in ("cancelled", "declined") and not any(data.values()):
                return state, ()
            if upload and state == "acknowledged":
                return "acknowledged", ()
            if not upload and state == "received" and all(item.matches(data[i]) for i, item in enumerate(items)):
                return "received", tuple(bytes(data[i]) for i in range(len(items)))
    except (OSError, ValueError, RecursionError, subprocess.TimeoutExpired):
        pass
    # A late cancellation, a crash or an empty reply cannot prove the remote stopped.
    return "unconfirmed", ()
