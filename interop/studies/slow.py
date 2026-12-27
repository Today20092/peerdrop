"""slow.py - Time one v2 item without changing the clock or deadlines.

sh interop/studies/isolated.sh slow "$CLI" smoke

Use rust-to-python or python-to-rust in place of smoke for a ten-minute run.
Use short-source or silent-source to check an interrupted transfer.
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

import asyncio
from hashlib import file_digest
import json
import os
from pathlib import Path
from time import monotonic_ns
from unittest.mock import patch

from lab import check_binary, check_lab

if __name__ == "__main__":
    sys.path.insert(0, "/interop/python")
import pair_matrix
from peerdrop_py import rules
from peerdrop_py.v2 import frames, pause, send


class Movement:
    """Count completed Python data writes without recording filenames or item IDs."""

    def __init__(self):
        self.first = self.last = self.total = self.count = self.gap = 0

    def wrote(self, total):
        now = monotonic_ns()
        assert total > self.total
        if self.count:
            self.gap = max(self.gap, now - self.last)
        else:
            self.first = now
        self.total = total
        self.count += 1
        self.last = now

    def result(self, expected, smoke):
        span = self.last - self.first
        assert self.total == expected and self.count >= 2
        assert self.gap < frames.DATA * 10**9
        assert smoke or span > frames.NO_CHANGE * 10**9
        return {"bytes": self.total, "writes": self.count, "span_ms": span // 10**6, "max_gap_ms": self.gap // 10**6}


async def run_pair(direction, smoke, interruption=None):
    receiving = direction == "rust-to-python"
    home = Path.cwd() / direction
    home.mkdir()
    source, inbox = home / "sample.bin", home / "inbox"
    small = smoke or interruption is not None
    rate = 4096 if small else 1024
    size = (16 if small else 624) * 1024
    source.write_bytes(bytes(range(256)) * (size // 256))
    moved = Movement()
    cli, observed, body = pair_matrix.cli, pause.Board.moved, send.Sending._send_body
    ends = pair_matrix.ends
    failed_at = None

    def results(report):
        nonlocal failed_at
        if interruption is not None:
            (item,) = report["items"]
            assert item["status"] == "failed" and item["reason"] == "not_received"
            failed_at = monotonic_ns()
        return ends(report)

    def local(program, folder, command, *args):
        if command in ("serve", "send"):
            args += ("--route-policy", "direct_only")
        if command == "send":
            args += ("--max-rate", f"{rate // 1024}K")
        return cli(program, folder, command, *args)

    def receiver(board, item, done):
        observed(board, item, done)
        moved.wrote(done)

    async def paced(sender, stream, file, hasher, length, first, pack, run):
        assert length == size and not first and not pack
        start = monotonic_ns()

        async def read(reader, requested):
            if moved.total and interruption == "short-source":
                return b""
            if moved.total and interruption == "silent-source":
                await asyncio.Future()  # the receiver must stop waiting on its own
            due = moved.total / rate - (monotonic_ns() - start) / 10**9
            if due > 0 and moved.total < size:
                await asyncio.sleep(due)
            return await run(reader, min(requested, 4096))

        class Out:
            async def write_all(self, data):
                await stream.write_all(data)
                moved.wrote(moved.total + len(data))

        return await body(sender, Out(), file, hasher, length, first, pack, read)

    hook = (
        patch.object(pause.Board, "moved", receiver) if receiving else patch.object(send.Sending, "_send_body", paced)
    )
    # This checks deadlines alone. A separate network namespace ensures
    # loopback. Python cannot currently provide the local_only binding.
    peer = await pair_matrix.Receiver.open(home / "python", receiving, route_policy="direct_only")
    try:
        exchange = pair_matrix.to_python if receiving else pair_matrix.to_rust
        with patch.object(pair_matrix, "cli", local), patch.object(pair_matrix, "ends", results), hook:
            started = monotonic_ns()
            receipt, negotiated = await exchange("/peerdrop", home, peer, source, inbox)
            finished = monotonic_ns()
        assert negotiated and started <= moved.first <= moved.last <= finished
        if interruption is not None:
            assert receipt is None and failed_at and moved.count == 1 and moved.total == 4096
            assert all(entry.name == rules.PARTIALS for entry in inbox.iterdir())
            elapsed = (failed_at - moved.last) // 10**6
            if interruption == "silent-source":
                assert frames.DATA * 1000 <= elapsed < 80000
            else:
                assert elapsed < frames.DATA * 1000
            return {
                "direction": direction,
                "case": interruption,
                "bytes_sent": moved.total,
                "wait_ms": elapsed,
                "reason": "not_received",
                "saved": False,
            }
        assert receipt == "saved"
        assert [p.name for p in inbox.iterdir()] == [source.name]
        with source.open("rb") as sent, (inbox / source.name).open("rb") as got:
            assert file_digest(sent, "sha256").digest() == file_digest(got, "sha256").digest()
        return {
            "direction": direction,
            "rate": rate,
            "first_write_ms": (moved.first - started) // 10**6,
            "exchange_ms": (finished - started) // 10**6,
            **moved.result(size, smoke),
            "saved": True,
            "matched": True,
        }
    finally:
        await peer.endpoint.close()


async def main():
    check_lab()
    release = json.loads(Path("/targets.json").read_bytes())["native"]
    check_binary("/peerdrop", release["binary_sha256"])
    assert frames.DATA == 60 and frames.NO_CHANGE == 600
    mode = os.environ["DIRECTION"]
    smoke = mode == "smoke"
    interruption = mode if mode in ("short-source", "silent-source") else None
    directions = pair_matrix.DIRECTIONS if smoke else ["python-to-rust" if interruption else mode]
    for direction in directions:
        assert direction in pair_matrix.DIRECTIONS
        timeout = 82 if interruption else 30 if smoke else 680
        observation = await asyncio.wait_for(run_pair(direction, smoke, interruption), timeout=timeout)
        print(json.dumps({"smoke": smoke, "release": release["release"], **observation}), flush=True)


if __name__ == "__main__":
    asyncio.run(main())
