"""Run from the checkout root. The listener's stdio is a private control channel."""

import argparse
import ipaddress
import secrets
import socket
from contextlib import ExitStack, contextmanager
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
    if expected is None:
        signal.alarm(3600)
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
            if expected is None:
                expected = json.loads(input())
                signal.alarm(180)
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


def send(pipe, value):
    pipe.write(json.dumps(value).encode() + b"\n")
    pipe.flush()


def receive(pipe):
    line = pipe.readline(65536)
    if not line.endswith(b"\n"):
        raise RuntimeError("control channel closed")
    return json.loads(line)


def matrix(args):
    return [
        [size, mode]
        for size in args.sizes
        for run in range(args.runs)
        for mode in args.modes[:: 1 if run % 2 == 0 else -1]
    ]


def address(value):
    ip = ipaddress.IPv4Address(value)
    if not (ip.is_loopback or ip in ipaddress.IPv4Network("100.64.0.0/10")):
        raise ValueError("manual mode requires a tailnet or loopback address")
    return str(ip)


def manual_listen(args):
    # Prepare one-shot listeners before packing the private rendezvous file.
    signal.alarm(3600)
    ip = address(args.ip or sp.check_output(["tailscale", "ip", "-4"], text=True).strip())
    plan = matrix(args)
    if not 1 <= len(plan) <= 30:
        raise ValueError("expected 1 to 30 samples")
    with ExitStack() as stack:
        tmp = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        sock = stack.enter_context(socket.socket())
        sock.bind((ip, 0))
        sock.listen()
        key = secrets.token_hex(32)
        targets, children = [], []
        for i, (size, mode) in enumerate(plan):
            child = stack.enter_context(launch([sys.executable, __file__, "--role", "listen"], sp.PIPE))
            stack.callback(child.stdin.close)
            children.append(child)
            send(child.stdin, [mode, size << 20, None, True])
            target = receive(child.stdout)
            if mode == "peerdrop":
                # Only the archiver and PeerDrop handle grant contents.
                os.link(target, tmp / str(i))
                target = str(i)
            targets.append(target)
        (tmp / "manifest").write_text(json.dumps([ip, sock.getsockname()[1], key, plan, targets]))
        with args.info_out.open("xb") as out:
            sp.run(["tar", "-cf", "-", "-C", tmp, "."], stdout=out, check=True)
        print("Private info file ready. Waiting for dialer.", flush=True)
        while True:
            conn, peer = sock.accept()
            with conn:
                conn.settimeout(10)
                with conn.makefile("rwb") as wire:
                    try:
                        address(peer[0])
                        if not secrets.compare_digest(key, receive(wire)):
                            continue
                    except (OSError, ValueError, TypeError, RuntimeError):
                        continue
                    conn.settimeout(200)
                    send(wire, "ready")
                    for child, (_, mode) in zip(children, plan, strict=True):
                        send(child.stdin, receive(wire))
                        send(child.stdin, receive(wire))
                        if mode == "peerdrop":
                            send(child.stdin, receive(wire))
                        result = receive(child.stdout)
                        if child.wait():
                            raise RuntimeError("listener failed")
                        send(wire, result)
                    return


def manual_dial(args, stack):
    with args.info_in.open("rb") as bundle:
        if os.fstat(bundle.fileno()).st_mode & 0o077:
            raise ValueError("set the info file permissions to 0600")
        manifest = sp.check_output(["tar", "-xOf", "-", "./manifest"], stdin=bundle)
    ip, port, key, plan, targets = json.loads(manifest)
    if plan != matrix(args) or len(targets) != len(plan):
        raise ValueError("listener and dialer settings differ")
    args.ip = address(ip)
    conn = stack.enter_context(socket.create_connection((args.ip, port), timeout=15))
    wire = stack.enter_context(conn.makefile("rwb"))
    send(wire, key)
    if receive(wire) != "ready":
        raise RuntimeError("listener unavailable")
    conn.settimeout(200)
    args.manual = wire, iter(enumerate(targets))


@contextmanager
def channel(root, mode, data, args):
    digest = hashlib.sha256(data).hexdigest()
    if args.info_in:
        wire, targets = args.manual
        i, target = next(targets)
        if mode == "peerdrop":
            target = root / "grant"
            with target.open("xb") as out:
                sp.run(["tar", "-xOf", args.info_in, f"./{i}"], stdout=out, check=True)
        send(wire, digest)
        yield target, wire, wire
        return
    cmd = [sys.executable, __file__, "--role", "listen"]
    if args.ssh:
        cmd = ["ssh", "-T", args.ssh, "cd peerdrop && python3 experiments/tailcat/bench.py --role listen"]
    with launch(cmd, sp.PIPE) as control:
        send(control.stdin, [mode, len(data), digest, bool(args.ssh)])
        target = receive(control.stdout)
        if args.ssh and mode == "peerdrop":
            sp.run(["scp", "-q", f"{args.ssh}:{target}", root / "grant"], check=True)
            target = root / "grant"
        yield target, control.stdin, control.stdout
        if control.wait():
            raise RuntimeError("listener failed")


def trial(root, mode, data, args):
    remote = bool(args.ssh or args.info_in)
    with channel(root, mode, data, args) as (target, writer, reader):
        src = root / "payload"
        trace = root / "trace"
        if mode == "peerdrop":
            src.write_bytes(data)
            command = [PD, "--home", root / "client", "send", src, "--to", target, "--local", "--trace-out", trace]
        else:
            if mode == "iroh":
                key, port = target.split("@")
                target = f"{key}@{args.ip}:{port}"
            command = [RAW if mode == "iroh" else TC, target]
            src.write_bytes(b"!" + data)
        with src.open("rb") as f:
            send(writer, "go")
            start = clock()
            with launch(command, f, home=root) as client:
                client.stdout.read()
                sender = finish(client)
        if mode == "peerdrop":
            send(writer, "receipt")
        ready, setup, first, end, receiver, digest = receive(reader)
        if digest != hashlib.sha256(data).hexdigest():
            raise RuntimeError("receiver digest mismatch")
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
    transport = parser.add_mutually_exclusive_group()
    transport.add_argument("--ssh")
    transport.add_argument("--info-in", type=Path)
    transport.add_argument("--info-out", type=Path)
    parser.add_argument("--ip")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--sizes", type=int, nargs="+", default=[1, 100])
    parser.add_argument(
        "--modes", nargs="+", choices=["tailcat", "iroh", "peerdrop"], default=["tailcat", "iroh", "peerdrop"]
    )
    parser.add_argument("--out", type=Path, default=Path("samples.json"))
    args = parser.parse_args()
    signal.signal(signal.SIGALRM, lambda *_: sys.exit("timeout"))
    if args.info_out:
        if args.role != "listen":
            parser.error("--info-out requires --role listen")
        return manual_listen(args)
    if args.role == "listen":
        if args.info_in:
            parser.error("--info-in requires --role dial")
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
    with ExitStack() as stack:
        if args.info_in:
            manual_dial(args, stack)
        run_trials(args)


def run_trials(args):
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
