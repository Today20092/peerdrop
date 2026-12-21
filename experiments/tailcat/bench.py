"""Run from the checkout root. The listener's stdio is a private control channel."""

import argparse
import hashlib
import json
import os
import signal
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path

BIN = Path(__file__).resolve().parents[2] / "target/release"
PD = BIN / "peerdrop"
RAW = BIN / "raw97"
TC = Path.home() / "go/bin/tailcat"
clock = time.monotonic


def emit(data):
    print(json.dumps(data), flush=True)


def finish(p, stop=False):
    if stop:
        p.terminate()
    _, status, usage = os.wait4(p.pid, 0)
    p.returncode = os.waitstatus_to_exitcode(status)
    if p.returncode and not stop:
        raise RuntimeError(f"{Path(p.args[0]).name} exited {p.returncode}")
    return dict(
        cpu_ms=1000 * (usage.ru_utime + usage.ru_stime),
        rss_mib=usage.ru_maxrss / (1048576 if sys.platform == "darwin" else 1024),
    )


def launch(cmd, stdin=sp.DEVNULL, home=None):
    env = os.environ.copy()
    if cmd[0] == TC:
        env.update(HOME=str(home), XDG_CONFIG_HOME=str(home))
        env.pop("TAILCAT_ADDR_FILE", None)
    return sp.Popen(cmd, stdin=stdin, stdout=sp.PIPE, stderr=sp.DEVNULL, env=env)


def listen(root):
    if sys.stdin.isatty() or sys.stdout.isatty():
        sys.exit("Start via dial over SSH")
    mode, size, expected, remote = json.loads(input())
    if not remote:
        os.environ["TS_DEBUG_TAILCAT_LOCAL_DERP"] = "true"
    inbox = root / "in"
    inbox.mkdir()
    if mode == "peerdrop":
        base = [PD, "--home", root / "server"]
        server = launch([*base, "serve", "--local"])
    else:
        server = launch([TC, "--json"] if mode == "tailcat" else [RAW], home=root)
    with server:
        try:
            line = server.stdout.readline()
            if not line:
                raise RuntimeError("listener failed")
            if mode == "peerdrop":
                link = root / "grant"
                sp.run(
                    [*base, "token", "create", "--into", inbox, "--expires", "1h", "--link-file", link],
                    check=True,
                    capture_output=True,
                )
                target = str(link)
            elif mode == "tailcat":
                target = json.loads(line)["listenAddr"]
            else:
                target = line.decode().strip()
            emit(target)
            input()
            ready = clock()
            if mode == "peerdrop":
                dest = inbox / "payload"
                # Observe the first buffered write to the staged payload.
                first = None
                while not dest.is_file():
                    if first is None:
                        try:
                            for path in inbox.glob("*/*/*"):
                                if not path.suffix and path.is_file() and path.stat().st_size:
                                    first = clock()
                                    break
                        except FileNotFoundError:
                            pass  # Atomic publish raced the directory walk.
                    time.sleep(0.001)
                with dest.open("rb") as f:
                    digest = hashlib.file_digest(f, "sha256").hexdigest()
                count = dest.stat().st_size
                setup = None
            else:
                stream = server.stdout
                if stream.read(1) != b"!":
                    raise RuntimeError("missing marker")
                setup = clock()
                h = hashlib.sha256()
                block = stream.read(1)
                first = clock()
                count = 0
                while block:
                    count += len(block)
                    h.update(block)
                    block = stream.read1(65536)
                digest = h.hexdigest()
            if count != size or digest != expected:
                raise RuntimeError("verification failed")
            end = clock()
            if mode == "peerdrop":
                input()
            usage = finish(server, mode == "peerdrop")
            emit([ready, setup, first, end, usage, digest])
        finally:
            if server.returncode is None:
                server.kill()


def trial(root, mode, data, args):
    remote = args.ssh is not None
    cmd = [sys.executable, __file__, "--role", "listen"]
    if remote:
        cmd = ["ssh", "-T", args.ssh, "cd peerdrop && python3 experiments/tailcat/bench.py --role listen"]
    with launch(cmd, sp.PIPE) as control:

        def send(value):
            control.stdin.write(json.dumps(value).encode() + b"\n")
            control.stdin.flush()

        send([mode, len(data), hashlib.sha256(data).hexdigest(), remote])
        target = json.loads(control.stdout.readline())
        src = root / "payload"
        trace = root / "trace"
        if mode == "peerdrop":
            if remote:
                sp.run(["scp", "-q", f"{args.ssh}:{target}", root / "grant"], check=True)
                target = root / "grant"
            src.write_bytes(data)
            command = [PD, "--home", root / "client", "send", src, "--to", target, "--local", "--trace-out", trace]
        else:
            if mode == "iroh":
                key, port = target.split("@")
                target = f"{key}@{args.ip}:{port}"
            command = [RAW if mode == "iroh" else TC, target]
            src.write_bytes(b"!" + data)
        with src.open("rb") as f:
            send("go")
            start = clock()
            with launch(command, f, home=root) as client:
                client.stdout.read()
                sender = finish(client)
        if mode == "peerdrop":
            send("receipt")
        ready, setup, first, end, receiver, digest = json.loads(control.stdout.readline())
        if control.wait():
            raise RuntimeError("listener failed")
        origin = ready if remote else start
        if mode == "peerdrop":
            events = [json.loads(line) for line in trace.read_text().splitlines()]
            setup_ms = next((e["at_ms"] for e in events if e["event"] == "path"), None)
            first_ms = None if first is None else 1000 * (first - origin)
            route = next((e.get("way") for e in events if e["event"] == "path"), None)
        else:
            setup_ms, first_ms = (1000 * (t - origin) for t in (setup, first))
            route = "direct" if mode == "iroh" else "unobserved"
        return dict(
            mode=mode,
            mib=len(data) >> 20,
            sha256=digest,
            setup_ms=setup_ms,
            first_ms=first_ms,
            completion_ms=1000 * (end - origin),
            MB_s=len(data) / 1e6 / (end - origin),
            sender=sender,
            receiver=receiver,
            route=route,
        )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--role", choices=["listen", "dial"], default="dial")
    parser.add_argument("--ssh")
    parser.add_argument("--ip")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--sizes", type=int, nargs="+", default=[1, 100])
    parser.add_argument(
        "--modes", nargs="+", choices=["tailcat", "iroh", "peerdrop"], default=["tailcat", "iroh", "peerdrop"]
    )
    parser.add_argument("--out", type=Path, default=Path("samples.json"))
    args = parser.parse_args()
    signal.signal(signal.SIGALRM, lambda *_: sys.exit("timeout"))
    if args.role == "listen":
        signal.alarm(180)
        with tempfile.TemporaryDirectory() as tmp:
            listen(Path(tmp))
        return
    if args.ssh:
        print(
            "Remote command (started automatically via SSH): cd peerdrop && python3 experiments/tailcat/bench.py --role listen"
        )
        if not args.ip:
            parser.error("set --ip to the listener's reachable IPv4")
    else:
        args.ip = "127.0.0.1"
    rows = []
    for size in args.sizes:
        data = os.urandom(size << 20)
        for run in range(args.runs):
            for mode in args.modes[:: 1 if run % 2 == 0 else -1]:
                print(mode, size, run + 1, flush=True)
                signal.alarm(190)
                with tempfile.TemporaryDirectory() as tmp:
                    row = trial(Path(tmp), mode, data, args)
                signal.alarm(0)
                rows.append(dict(row, run=run + 1))
                args.out.write_text(json.dumps(rows, indent=2) + "\n")


if __name__ == "__main__":
    os.umask(0o077)
    main()
