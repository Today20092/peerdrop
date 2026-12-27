"""Run one peerdrop-app/1 job over standard input and output.

    uv run python sidecar.py

Set PEERDROP_CLI to the local command. Send {"op":"hello","v":1} on its own line
to list available jobs. For a complete example, run uv run python sidecar_host.py accept.
"""

import asyncio
import json
import os
import re
import secrets
import sys
import tempfile
from pathlib import Path

if __name__ == "__main__" and sys.argv[1:] in (["-h"], ["--help"]):
    print(__doc__)
    sys.exit(0)

from live import digests
from pair_matrix import Receiver, to_python
from sidecar_cli import OPERATIONS, operate

LIMIT = 1024  # bytes, including LF
SIZE = 4096
STOP = {"op": "shutdown"}


def unique(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError
    return obj


def read():
    line = sys.stdin.buffer.readline(LIMIT + 1)
    if not line:
        return None
    if len(line) > LIMIT or not line.endswith(b"\n"):
        raise ValueError
    message = json.loads(line.decode("utf-8"), object_pairs_hook=unique)
    if not isinstance(message, dict):
        raise ValueError
    return message


def emit(event, **body):
    line = json.dumps({"event": event, **body}, separators=(",", ":")).encode() + b"\n"
    if len(line) > LIMIT:
        raise ValueError
    sys.stdout.buffer.write(line)
    sys.stdout.buffer.flush()


async def sample(program, decide):
    with tempfile.TemporaryDirectory() as name:
        folder = Path(name)
        source, inbox = folder / "out" / "sample.bin", folder / "in"
        source.parent.mkdir()
        source.write_bytes(bytes(range(256)) * (SIZE // 256))
        expected = digests(source.parent)
        peer = await Receiver.open(folder / "python", True)
        try:
            result, _ = await to_python(program, folder, peer, source, inbox, decide=decide)
            if result == "saved" and digests(inbox) == expected:
                return "saved"
            if result == "user_declined" and not digests(inbox):
                return "declined"
            return "unconfirmed"
        finally:
            await peer.endpoint.close()


async def handle(program, job):
    """Read at most one command ahead. Only the receiver's actual prompt can enable consent."""
    prompt = None
    decision = asyncio.get_running_loop().create_future()

    async def choose():
        nonlocal prompt
        prompt = secrets.token_hex(8)
        emit("offered", job=job, prompt=prompt, items=["a"], bytes=SIZE)
        return await decision

    async def send():
        try:
            async with asyncio.timeout(45):
                return await sample(program, choose)
        except Exception:
            # A diagnostic, path, link or exception from a peer never belongs in the event stream.
            return "unconfirmed" if decision.done() and not decision.cancelled() and decision.result() else "failed"

    emit("started", job=job, attempt=1, peer="peer-a", delivery="d1")
    invalid = False
    running = asyncio.create_task(send())
    incoming = asyncio.create_task(asyncio.to_thread(read))
    try:
        while True:
            done, _ = await asyncio.wait([running, incoming], return_when=asyncio.FIRST_COMPLETED)
            if running in done:
                outcome = running.result()
                break
            command = incoming.result()
            if command is None or command == STOP or command == {"op": "cancel", "job": job}:
                if command and command["op"] == "cancel":
                    emit("cancel_requested", job=job)
                    incoming = asyncio.create_task(asyncio.to_thread(read))
                if not decision.done():
                    running.cancel()
                    outcome = "cancelled"
                else:
                    # Consent already left this host. Drain the outcome, preserving a confirmed commit.
                    outcome = await running
                break
            if not (
                prompt
                and not decision.done()
                and set(command) == {"op", "job", "prompt", "accept"}
                and command["op"] == "consent"
                and command["job"] == job
                and command["prompt"] == prompt
                and type(command["accept"]) is bool
            ):
                raise ValueError
            if command["accept"]:
                emit("accepted", job=job, prompt=prompt, selected=["a"])
            decision.set_result(command["accept"])
            incoming = asyncio.create_task(asyncio.to_thread(read))
    except (ValueError, RecursionError):
        if not decision.done():
            emit("ended", job=job, outcome="failed", reason="invalid_request")
            raise
        # A second, invalid answer cannot undo consent or erase a file already committed.
        invalid = True
        outcome = await running
    finally:
        if not running.done():
            running.cancel()
        await asyncio.gather(running, return_exceptions=True)
    extra = {}
    if outcome == "saved":
        emit("committed", job=job, item="a")
    elif outcome == "declined":
        extra = {"reason": "user_declined", "prompt": prompt}
    elif outcome == "unconfirmed":
        extra = {"reason": "unconfirmed"}
    elif outcome == "failed":
        extra = {"reason": "peer_error"}
    emit("ended", job=job, outcome=outcome, **extra)
    if invalid:
        raise ValueError
    return await incoming


async def run(program):
    hello = read()
    if hello is None:
        return 0
    if hello != {"op": "hello", "v": 1} or type(hello.get("v")) is not int:
        emit("error", reason="unsupported_version")
        return 2
    emit(
        "ready",
        v=1,
        app="peerdrop-app/1",
        operations=["send_sample", "consent", "cancel", "shutdown", *OPERATIONS],
        max_frame=LIMIT,
        max_pending=1,
    )
    request = read()
    if request is not None and request != STOP:
        job = request.get("job")
        if not isinstance(job, str) or not re.fullmatch("j[1-9][0-9]{0,5}", job):
            raise ValueError
        if request == {"op": "send_sample", "job": job}:
            request = await handle(program, job)
        else:
            request = await operate(program, request, read, emit)
    if request is not None:
        if request != STOP:
            raise ValueError
        emit("stopped")
    return 0


if __name__ == "__main__":
    root = Path(__file__).resolve().parents[2]
    default = (
        Path(os.getenv("CARGO_TARGET_DIR", root / "target"))
        / "debug"
        / ("peerdrop.exe" if os.name == "nt" else "peerdrop")
    )
    try:
        sys.exit(asyncio.run(run(Path(os.getenv("PEERDROP_CLI", default)).resolve())))
    except (ValueError, RecursionError):
        print("invalid_request", file=sys.stderr)
        sys.exit(2)
    except OSError:
        sys.exit(1)
