"""Cold CLI transfer comparison. See docs/benchmarks/transfer.md."""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

from bench_data import create_data, verify_data
from bench_report import summarize

CASES = {
    "smoke": (3, 1024),
    "tiny": (1, 1024),
    "medium": (1, 1 << 20),
    "bulk": (1, 100 << 20),
    "gib": (1, 1 << 30),
    "many": (10000, 1024),
    "large": (1, 50_000_000_000),
}
SSH = ["-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes", "-o", "ConnectTimeout=15"]
LIMIT = 3600


def digest(binary):
    with open(binary, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def space(root, size):
    if shutil.disk_usage(root).free < (30 << 30) + size + size // 10:
        raise RuntimeError("insufficient free space")


def cli(home, binary, *args):
    return subprocess.Popen(
        [binary, *args],
        cwd=home,
        env=os.environ | {"PEERDROP_HOME": str(home / "state")},
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        encoding="utf-8",
    )


def reply(proc, timeout, peer=None):
    try:
        deadline = time.monotonic() + timeout
        while True:
            try:
                output, _ = proc.communicate(timeout=1 if peer else timeout)
                break
            except subprocess.TimeoutExpired:
                if peer is None or peer.poll() is not None or time.monotonic() >= deadline:
                    raise
        result = json.loads(output)
        if proc.returncode or not result.get("ok"):
            raise RuntimeError("command failed")
        return result
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()


def receive(binary, case, policy):
    binary = Path(binary).resolve(strict=True)
    count, size = CASES[case]
    # Relative to the login directory, so SFTP works on Windows and Unix.
    space(Path.cwd(), count * size)
    with tempfile.TemporaryDirectory(dir=".", prefix="pdbench-") as tmp:
        root = Path(tmp)
        inbox = root / "inbox"
        inbox.mkdir()
        server = cli(root, binary, "serve", "--once", "--timeout", "1h", "--route-policy", policy)
        try:
            if server.stdout is None or json.loads(server.stdout.readline()).get("event") != "ready":
                raise RuntimeError("receiver startup failed")
            reply(
                cli(
                    root,
                    binary,
                    "token",
                    "create",
                    "--into",
                    "inbox",
                    "--uses",
                    "1",
                    "--max-total-bytes",
                    str(count * size),
                    "--link-file",
                    "grant.secret",
                ),
                30,
            )
            print(json.dumps([root.name, digest(binary), platform.system()]), flush=True)
            # Drain the server even for large receipts. Closing the control channel
            # cancels an unused grant, and a failed server ends the SSH session.
            confirmed = threading.Event()

            def watch_sender():
                if os.read(0, 1) == b"1":
                    confirmed.set()
                elif server.poll() is None:
                    server.kill()

            threading.Thread(target=watch_sender, daemon=True).start()
            server.communicate(timeout=LIMIT)
            if server.returncode or not confirmed.wait(60):
                return 1
            verify_data(inbox / "payload", count, size)
            if len(list(inbox.iterdir())) != 1:
                return 1
            print("verified", flush=True)
            return 0
        finally:
            if server.poll() is None:
                server.kill()
                server.wait()


def sample(args, work, binary, row):
    policy = args.policy
    if args.host:
        folder = "C:/ProgramData/PeerDrop34/receiver/" if args.windows_kit else "peerdrop-bench/"
        command = [
            "ssh",
            *SSH,
            args.host,
            folder + "python.exe" if args.windows_kit else args.remote_python,
            folder + "bench_transfer.py",
            "--receive",
            folder + ("peerdrop.exe" if args.windows_kit else args.remote_binary),
            args.case,
            policy,
        ]
    else:
        command = [sys.executable, str(Path(__file__).resolve()), "--receive", str(args.receiver), args.case, policy]
    with tempfile.TemporaryDirectory(dir=work) as tmp, tempfile.TemporaryFile() as output:
        home = Path(tmp)
        link = home / "grant.secret"
        row["stage"] = "receiver"
        with subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=output, stderr=subprocess.DEVNULL, cwd=work, text=True
        ) as peer:
            try:
                deadline = time.monotonic() + 60
                while not os.fstat(output.fileno()).st_size:
                    if peer.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError("receiver not ready")
                    time.sleep(0.05)
                output.seek(0)
                folder, fingerprint, system = json.loads(output.readline())
                if not re.fullmatch(r"pdbench-[a-z0-9_]+", folder) or not re.fullmatch("[0-9a-f]{64}", fingerprint):
                    raise ValueError("invalid receiver")
                row["receiver_sha256"] = fingerprint
                row["receiver_os"] = system if system in ("Windows", "Darwin", "Linux") else "other"
                row["stage"] = "grant"
                if args.host:
                    subprocess.run(
                        ["scp", *SSH, "-q", f"{args.host}:{folder}/grant.secret", link],
                        timeout=30,
                        check=True,
                        capture_output=True,
                    )
                else:
                    link = work / folder / "grant.secret"
                row["stage"] = "send"
                start = time.monotonic()
                result = reply(
                    cli(home, binary, "send", str(work / "payload"), "--to", str(link), "--route-policy", policy),
                    LIMIT,
                    peer,
                )
                row["seconds"] = time.monotonic() - start
                if result.get("state") != "arrived":
                    raise RuntimeError("missing receipt")
                path = result.get("path") or {}
                row["path"] = "direct" if path.get("direct") else "relay" if path.get("relay") else "unknown"
                if row["path"] != "direct" or path.get("relay"):
                    raise RuntimeError("unconfirmed direct path")
                row["stage"] = "verify"
                peer.communicate("1\n", timeout=LIMIT)
                output.seek(0)
                output.readline()
                if peer.returncode or output.readline().strip() != b"verified":
                    raise RuntimeError("verification failed")
                row.update(ok=True, stage="complete")
            finally:
                if peer.poll() is None:
                    if peer.stdin and not peer.stdin.closed:
                        peer.stdin.close()
                    try:
                        peer.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        peer.kill()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    endpoint = parser.add_mutually_exclusive_group(required=True)
    endpoint.add_argument("--receiver", type=Path)
    endpoint.add_argument("--host", help="trusted SSH config alias")
    parser.add_argument("--windows-kit", action="store_true", help="use the portable Windows receiver in ProgramData")
    parser.add_argument("--remote-python", choices=["python", "python3"], default="python3")
    parser.add_argument("--remote-binary", choices=["peerdrop", "peerdrop.exe"], default="peerdrop")
    parser.add_argument("--policy", choices=["local_only", "direct_only"], default="local_only")
    parser.add_argument("--case", choices=CASES, default="smoke")
    parser.add_argument("--pairs", type=int, choices=[1, 5], default=1)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--allow-large", action="store_true")
    args = parser.parse_args()
    if args.windows_kit and not args.host:
        parser.error("--windows-kit requires --host")
    count, size = CASES[args.case]
    total = 2 * args.pairs * count * size
    if total > 1 << 30 and not args.allow_large:
        parser.error(f"{total:,} payload bytes planned. Use --allow-large to confirm capacity.")
    if args.host and not re.fullmatch("[A-Za-z0-9][A-Za-z0-9_.-]*", args.host):
        parser.error("use a configured SSH alias")
    if args.receiver:
        args.receiver = args.receiver.resolve(strict=True)
    builds = {"base": args.base.resolve(strict=True), "candidate": args.candidate.resolve(strict=True)}
    samples = []
    report = dict(
        case=args.case,
        files=count,
        bytes_per_file=size,
        planned_bytes=total,
        policy=args.policy,
        sender_os=platform.system(),
        remote=bool(args.host),
        samples=samples,
        sha256={k: digest(v) for k, v in builds.items()},
    )
    with tempfile.TemporaryDirectory(dir=".", prefix="pdbench-") as tmp, args.out.open("x", encoding="utf-8") as out:
        work = Path(tmp)
        space(work, count * size * (1 if args.host else 2))
        create_data(work / "payload", count, size)
        for pair in range(1, args.pairs + 1):
            for build in list(builds) if pair % 2 else list(reversed(builds)):
                row = dict(pair=pair, build=build, ok=False, seconds=0.0, bytes=count * size, stage="setup")
                samples.append(row)
                try:
                    sample(args, work, builds[build], row)
                    if row["receiver_sha256"] != samples[0]["receiver_sha256"]:
                        row.update(ok=False, stage="receiver_changed")
                except (RuntimeError, ValueError, OSError, subprocess.SubprocessError):
                    print(f"{build} failed at {row['stage']}", file=sys.stderr)
                if not row["ok"]:
                    break
            if not samples[-1]["ok"]:
                break
        report["summary"] = summarize(samples, args.pairs)
        json.dump(report, out, indent=2)
        print(report["summary"]["verdict"])
        return 0 if report["summary"]["verdict"] in ("pass", "smoke") else 1


if __name__ == "__main__":
    if sys.argv[1:2] == ["--receive"]:
        sys.exit(receive(*sys.argv[2:]))
    sys.exit(main())
