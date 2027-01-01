"""Receive the Rust lan-bench example in a private temporary inbox.

Only the two public endpoint IDs supplied on stdin may send a fixed set of
synthetic files:

    uv run python bench_lan.py < SETUP_LINE

Exchange setup lines over an authenticated channel. See
docs/benchmarks/transfer-performance.md.
"""

import asyncio
import json
import re
import sys
import tempfile
from pathlib import Path

from blake3 import blake3

from peerdrop_py.peer import Peer
from peerdrop_py.v2.packed import zstd

SMALL = tuple(f"small{i}" for i in range(5))
KINDS = (*SMALL, "events", "records", "random")


class Receiver(Peer):
    allowed: frozenset[str] = frozenset()

    async def open_to(self, peer, conn, within=None, unlisted=None):
        return peer in self.allowed and await super().open_to(peer, conn, within, unlisted)

    async def connected(self, session, first):
        if session.negotiated.peer_id not in self.allowed:
            session.conn.close(0, b"")
            return
        try:
            await super().connected(session, first)
        finally:
            self.report({"event": "session_ended"})


def settings(line: bytes) -> tuple[frozenset[str], int, int]:
    setup = json.loads(line)
    if not isinstance(setup, dict) or set(setup) != {"ids", "rounds", "mib"}:
        raise ValueError("expected ids, rounds and mib")
    ids, rounds, mib = setup["ids"], setup["rounds"], setup["mib"]
    if (
        not isinstance(ids, list)
        or len(ids) != 2
        or any(not isinstance(key, str) or not re.fullmatch("[0-9a-f]{64}", key) for key in ids)
        or ids[0] == ids[1]
        or type(rounds) is not int
        or not 1 <= rounds <= 6
        or type(mib) is not int
        or not 1 <= mib <= 32
    ):
        raise ValueError("expected two distinct sender IDs, 1–6 rounds and 1–32 MiB")
    return frozenset(ids), rounds, mib << 20


def verify(inbox: Path, expected: dict[str, str], size: int) -> None:
    record = b'{"task":"export","status":"completed","items":42}\n'
    events = (record * (size // len(record) + 1))[:size]
    records = bytearray()
    i = 0
    while len(records) < size:
        records.extend(b'{"task":"export","status":"completed","items":%d,"part":%d}\n' % (i % 113, i))
        i += 1
    random = blake3().digest(length=size)
    data = {"events": events, "records": records[:size], "random": random}
    for name, kind in expected.items():
        if (inbox / name).read_bytes() != (random[:1024] if kind in SMALL else data[kind]):
            raise ValueError("incorrect file content")


async def run(root: Path, allowed: frozenset[str], rounds: int, size: int):
    expected = {f"{n}-{mode}-{kind}.dat": kind for n in range(rounds) for mode in range(2) for kind in KINDS}
    pending = expected.copy()
    complete = asyncio.Event()
    received = ended = 0

    async def accept(offer):
        items = offer["items"]
        if len(items) != 1 or items[0].get("kind") != "file":
            return False
        name = items[0].get("path")
        if name not in pending or items[0].get("size") != (1024 if pending[name] in SMALL else size):
            return False
        del pending[name]
        return True

    def report(event):
        nonlocal received, ended
        if event["event"] == "received":
            received += 1
        if event["event"] == "session_ended":
            # Wait for the last receipt to reach the sender. If it already
            # closed an incomplete session, fail instead of waiting 15 minutes.
            ended += 1
            if received < ended * len(KINDS) or ended == 2 * rounds:
                complete.set()

    inbox = root / "inbox"
    peer = await Receiver.open(root / "state", listen=True, report=report, route_policy="direct_only")
    peer.allowed = allowed
    peer.max_bytes = size
    peer.compress = True
    peer.inbox = inbox
    peer.ask = accept
    serving = asyncio.create_task(peer.serve())
    try:
        port = int(peer.endpoint.bound_sockets()[0].rpartition(":")[2])
        print(json.dumps({"id": peer.id, "port": port}), flush=True)
        async with asyncio.timeout(15 * 60):
            await complete.wait()
    finally:
        serving.cancel()
        await asyncio.gather(serving, return_exceptions=True)
        await peer.endpoint.close()
    if pending or received != len(expected):
        raise ValueError("incomplete set of files")
    verify(inbox, expected, size)
    print(json.dumps({"verified": received, "byte_for_byte": True}))


if __name__ == "__main__":
    if {"-h", "--help"} & set(sys.argv[1:]):
        sys.exit(print(__doc__))
    if zstd is None:
        sys.exit("This comparison needs Python 3.14 or later with compression.zstd.")
    setup = settings(sys.stdin.buffer.readline(2048))
    with tempfile.TemporaryDirectory(prefix="peerdrop-lan-") as folder:
        asyncio.run(run(Path(folder), *setup))
