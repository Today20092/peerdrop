"""One real v2 item across §3.4's ten-minute limit. No clock or deadline overrides."""

import asyncio
from hashlib import file_digest
import json
import os
from pathlib import Path
import sys
from time import monotonic_ns
from unittest.mock import patch

from lab import check_binary, check_lab

sys.path.insert(0, "/interop/python")
import pair_matrix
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


async def run_pair(direction, smoke):
    receiving = direction == "rust-to-python"
    home = Path.cwd() / direction
    home.mkdir()
    source, inbox = home / "sample.bin", home / "inbox"
    rate = 4096 if smoke else 1024
    size = (16 if smoke else 624) * 1024
    source.write_bytes(bytes(range(256)) * (size // 256))
    moved = Movement()
    cli, observed, body = pair_matrix.cli, pause.Board.moved, send.Sending._send_body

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
        with patch.object(pair_matrix, "cli", local), hook:
            receipt, negotiated = await exchange("/peerdrop", home, peer, source, inbox)
        assert negotiated and receipt == "saved"
        assert [p.name for p in inbox.iterdir()] == [source.name]
        with source.open("rb") as sent, (inbox / source.name).open("rb") as got:
            assert file_digest(sent, "sha256").digest() == file_digest(got, "sha256").digest()
        return {
            "direction": direction,
            "rate": rate,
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
    for direction in pair_matrix.DIRECTIONS if smoke else [mode]:
        assert direction in pair_matrix.DIRECTIONS
        observation = await asyncio.wait_for(run_pair(direction, smoke), timeout=30 if smoke else 680)
        print(json.dumps({"smoke": smoke, "release": release["release"], **observation}), flush=True)


if __name__ == "__main__":
    asyncio.run(main())
