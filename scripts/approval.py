"""Compare local approval latency in two PeerDrop builds on generated files.

    python scripts/approval.py BEFORE AFTER

Time from the first 'asked' event to 'receiving', the approval command's
exit and 'received'. Keep only timings. Only PeerDrop opens the link file.
"""

import argparse
import json
import math
import os
import queue
import statistics
import subprocess
import tempfile
import threading
import time
from pathlib import Path


def block(exe: Path, count: int, *, subset: bool = False):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        events = queue.Queue()

        def start(home, *args):
            return subprocess.Popen(
                [exe, "--home", root / home, *args],
                cwd=root,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
            )

        def command(*args):
            with start("receiver", *args) as child:
                try:
                    output, _ = child.communicate(timeout=20)
                except subprocess.TimeoutExpired:
                    child.kill()
                    raise
                if child.returncode:
                    raise RuntimeError(f"{args[0]} failed with exit code {child.returncode}")
                return json.loads(output)

        def listen(pipe):
            for line in pipe:
                event = json.loads(line)
                if event["event"] in ("asked", "ready", "receiving", "received"):
                    events.put((time.perf_counter_ns(), event))

        def expect(name):
            stamp, event = events.get(timeout=20)
            if event["event"] != name:
                raise RuntimeError(f"expected {name} from serve")
            return stamp, event

        with start("receiver", "serve", "--local", "--timeout", "90s") as server:
            listener = threading.Thread(target=listen, args=(server.stdout,), daemon=True)
            listener.start()
            try:
                expect("ready")
                command("token", "create", "--into", "inbox", "--ask", "--expires", "5m", "--link-file", "peer.link")
                if subset:
                    (root / "other.bin").write_bytes(os.urandom(8 << 20))
                rows = []
                for index in range(count):
                    name = f"hello-{index}.txt"
                    data = os.urandom(1024)
                    (root / name).write_bytes(data)
                    paths = [name, "other.bin"] if subset else [name]
                    choice = [f"--item={name}"] if subset else []
                    args = ["--local", "--to", "peer.link", "--attempts", "1", "--timeout", "18s"]
                    with start("sender", "send", *paths, *args) as sender:
                        try:
                            asked, question = expect("asked")
                            answer = command("approve", question["id"], *choice)
                            ack = time.perf_counter_ns()
                            accepting, incoming = expect("receiving")
                            saved, _ = expect("received")
                            output, _ = sender.communicate(timeout=20)
                        finally:
                            if sender.poll() is None:
                                sender.kill()
                    counts = json.loads(output)["items"]["counts"]
                    if answer["answer"] != "approve" or incoming["items"] != 1 or counts["saved"] != 1:
                        raise RuntimeError("expected one approval and one saved file")
                    if (root / "inbox" / name).read_bytes() != data:
                        raise RuntimeError("saved file differs")
                    if subset and (counts["skipped"] != 1 or (root / "inbox" / "other.bin").exists()):
                        raise RuntimeError("the receiver did not skip the other file")
                    rows.append(
                        dict(
                            accept_ms=(accepting - asked) / 1e6,
                            ack_ms=(ack - asked) / 1e6,
                            saved_ms=(saved - asked) / 1e6,
                        )
                    )
                return rows
            finally:
                server.terminate()
                server.wait(timeout=10)
                listener.join(timeout=3)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--per-block", type=int, default=5, choices=range(1, 11))
    args = parser.parse_args()
    builds = {"A": args.before.resolve(strict=True), "B": args.after.resolve(strict=True)}
    results = {"A": [], "B": []}
    for build in "ABBABAAB":
        results[build].extend(block(builds[build], args.per_block))
    block(builds["B"], 1, subset=True)
    for label, key in [("before", "A"), ("after", "B")]:
        rows = results[key]
        summary = {}
        for field in rows[0]:
            times = sorted(row[field] for row in rows)
            summary[field] = {"median": statistics.median(times), "p95": times[math.ceil(0.95 * len(times)) - 1]}
        print(json.dumps({"build": label, "summary": summary, "samples": rows}))


if __name__ == "__main__":
    main()
