"""Pause a 100 MiB send midway, retry it, and return numbers only.

The receiver runs `serve --local --route-policy direct_only` without `--once`, and
keeps running between the two attempts. Its link allows one use of at least 100 MiB.
"""

import json
import os
import re
import subprocess
import tempfile
import threading
import time
from pathlib import Path

from bench_transfer import cli, reply
from portable_route import classify_path

SIZE = 100 << 20
# 100 MiB takes about 12 s, which leaves time to pause.
RATE = "8M"
PROGRESS = re.compile(r"(\d+) of (\d+) bytes")


def interrupted_send(binary: Path, root: Path, grant: Path) -> dict:
    """Raise RuntimeError, ValueError, OSError or a subprocess error unless proven.

    The grant is only named to PeerDrop, never opened here.
    """
    binary, root, grant = (Path(p).resolve(strict=True) for p in (binary, root, grant))
    sample = root / "sample.bin"
    if sample.stat().st_size != SIZE:
        raise ValueError("sample.bin must be 100 MiB")
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        home = Path(tmp)
        start = time.monotonic()
        paused_at, transfer = _send_and_pause(binary, home, sample, grant)
        result = reply(cli(home, binary, "retry", transfer, "--timeout", "5m"), 310)
        seconds = time.monotonic() - start
    resumed = result.get("resumed_bytes")
    path = result.get("path") or {}
    if result.get("id", transfer) != transfer or result.get("state") != "arrived":
        raise RuntimeError("missing receipt")
    if not path.get("direct") or path.get("relay"):
        raise RuntimeError("unconfirmed direct path")
    if type(resumed) is not int or not 0 < resumed < SIZE:
        raise RuntimeError("no partial resume")
    return dict(
        route=classify_path(result), bytes=SIZE, paused_at_bytes=paused_at, resumed_bytes=resumed, seconds=seconds
    )


def _only_id(binary, home):
    transfers = reply(cli(home, binary, "list"), 30).get("transfers") or []
    if len(transfers) != 1:
        raise RuntimeError("transfer not found")
    return transfers[0]["id"]


def _send_and_pause(binary, home, sample, grant):
    """Return (progress bytes at the pause, transfer id)."""
    command = [binary, "send", str(sample), "--local", "--route-policy", "direct_only", "--to", str(grant)]
    command += ["--max-rate", RATE, "--timeout", "5m", "--progress"]
    midway = threading.Event()
    seen = []

    with subprocess.Popen(
        command,
        cwd=home,
        env=os.environ | {"PEERDROP_HOME": str(home / "state")},
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    ) as sender:
        stdout, stderr = sender.stdout, sender.stderr
        assert stdout is not None and stderr is not None

        def watch():
            # stderr names addresses: take the two numbers and drop the rest.
            for line in stderr:
                match = PROGRESS.fullmatch(line.strip())
                if match and int(match[2]) == SIZE and SIZE // 4 <= int(match[1]) < SIZE * 3 // 4:
                    if not midway.is_set():
                        seen.append(int(match[1]))
                        midway.set()
            midway.set()

        watcher = threading.Thread(target=watch, daemon=True)
        watcher.start()
        try:
            if not midway.wait(120) or not seen:
                raise RuntimeError("never paused midway")
            transfer = _only_id(binary, home)
            if reply(cli(home, binary, "pause", transfer), 30).get("paused") is not True:
                raise RuntimeError("pause not taken")
            sender.wait(timeout=30)
            watcher.join(timeout=5)
            # The reply to a paused send is not ok, so reply() would refuse it.
            first = json.loads(stdout.read())
            if first.get("ok") or first.get("reason") != "paused":
                raise RuntimeError("send was not paused")
        finally:
            if sender.poll() is None:
                sender.kill()
                sender.wait()
            watcher.join(timeout=5)
    return seen[0], transfer
