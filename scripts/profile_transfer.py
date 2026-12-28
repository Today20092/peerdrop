"""Sample the two ends of one generated local transfer. Raw profiles stay private.

See docs/benchmarks/processor.md for the build flags and the two profilers.
"""

import argparse
import ctypes
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time
from collections import Counter
from contextlib import ExitStack
from pathlib import Path

import real_network as net


def cost(stack):
    """Charge a sample to its innermost named frame. No inclusive totals."""
    for i, frame in enumerate(stack):
        if frame.startswith("<static>@") or frame == "??":
            continue
        key = frame.lower()
        if key in ("sendmsg", "sendto", "sendmmsg", "recvmsg", "recvmmsg", "recvfrom"):
            return "udp"
        if key in ("read", "readv", "pread", "pread64", "write", "writev", "pwrite", "pwrite64", "fdatasync", "fsync"):
            return "file_io"
        if (
            any(
                s in key
                for s in (
                    "memcpy",
                    "memmove",
                    "memset",
                    "alloc::alloc",
                    "alloc::raw_vec",
                    "__rdl_",
                    "__rust_alloc",
                    "malloc",
                    "calloc",
                    "realloc",
                    "::dealloc",
                )
            )
            or key == "free"
        ):
            return "copy_alloc"
        if any(s in key for s in ("blake3", "bao_tree", "bao::")):
            return "hash"
        if any(
            s in key
            for s in (
                "_aes",
                "aesni",
                "aes_gcm",
                "ghash",
                "chacha",
                "poly1305",
                "ring::aead",
                "aws_lc_rs::aead",
                "::seal_in_place",
                "::open_in_place",
                "::packetkey",
                "::headerprotection",
            )
        ):
            return "packet_cipher"
        if key.startswith(("syscall", "__syscall")):
            caller = stack[i + 1].lower() if i + 1 < len(stack) else ""
            return "runtime" if any(s in caller for s in ("tokio::", "futex", "waker::", "parking_lot")) else "other"
        if any(s in key for s in ("noq_proto::", "noq::", "noq_udp::", "quinn_proto::", "quinn::")):
            return "quic"
        if any(
            s in key
            for s in (
                "tokio::runtime",
                "tokio::sync",
                "futures_",
                "mio::",
                "futex",
                "waker::",
                "parking_lot",
                "epoll_wait",
                "epoll_ctl",
                "epoll_pwait",
                "::park",
            )
        ):
            return "runtime"
        if "clock_gettime" in key:
            return "clock"
        break
    return "other"


def cpu_ms(tree, peer):
    """gprofng prints each branch's inclusive seconds. Subtract its immediate children."""
    addresses = sorted(set(re.findall(r"<static>@(0x\w+) \(<peerdrop>\)", tree)))
    names = {}
    if addresses:
        lines = subprocess.check_output(["addr2line", "-Cf", "-e", peer, *addresses], text=True).splitlines()
        names = dict(zip(addresses, lines[::2], strict=True))
    frames = []
    totals = Counter()
    total = None
    for line in tree.splitlines():
        row = re.match(r"^\s*(\d+\.\d+)\s+\d+\.\d+[ |]*\+-(.*)", line)
        if not row:
            continue
        ms = round(float(row[1]) * 1000)
        depth = line.index("+-")
        while frames and frames[-1][0] >= depth:
            frames.pop()
        if frames:
            totals[frames[-1][2]] -= ms
        elif total is not None or row[2] != "<Total>":
            raise ValueError("expected one gprofng call tree")
        else:
            total = ms
        address = re.fullmatch(r"<static>@(0x\w+) \(<peerdrop>\)", row[2])
        name = names[address[1]] if address else row[2]
        group = cost([name, *(f[1] for f in reversed(frames))])
        totals[group] += ms
        frames.append((depth, name, group))
    if not total or sum(totals.values()) != total or min(totals.values()) < 0:
        raise ValueError("no usable CPU samples")
    return dict(totals.most_common())


def windows_ms(process):
    """Whole-process kernel and user times. Very Sleepy's stacks include idle threads."""
    times = [ctypes.c_uint64() for _ in range(4)]
    handle = ctypes.c_void_p(int(process._handle))
    if not ctypes.windll.kernel32.GetProcessTimes(handle, *(ctypes.byref(t) for t in times)):
        raise ctypes.WinError()
    return {"kernel": times[2].value // 10000, "user": times[3].value // 10000}


def profile(peer, destination, name, sleepy):
    out = destination / name
    out.mkdir()
    with tempfile.TemporaryDirectory(prefix="peerdrop-profile-") as home, ExitStack() as stack:
        root = Path(home)
        (root / "in").mkdir()
        source = root / "out" / name
        net.make(source, name)
        expected = net.digest(source)
        procs, profilers = {}, []

        def start(role, *args):
            cmd = [peer, "--home", role, *args, "--route-policy", "local_only"]
            if not sleepy:
                cmd = ["gprofng", "collect", "app", "-p", "1", "-o", out / f"{role}.er", *cmd]
            proc = stack.enter_context(
                subprocess.Popen(cmd, cwd=root, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
            )
            stack.callback(proc.kill)
            procs[role] = proc
            if sleepy and os.name == "nt":
                hidden = subprocess.STARTUPINFO()
                hidden.dwFlags |= subprocess.STARTF_USESHOWWINDOW
                hidden.wShowWindow = 0
                profiler = stack.enter_context(
                    subprocess.Popen(
                        [sleepy, "/q", "/a", str(proc.pid), "/o", out / f"{role}.sleepy"], cwd=root, startupinfo=hidden
                    )
                )
                stack.callback(profiler.kill)
                profilers.append(profiler)
            return proc

        receiver = start("receiver", "serve", "--once", "--timeout", "10m")
        assert receiver.stdout
        ready = next((line for line in receiver.stdout if line.startswith(b"{")), b"{}")
        if json.loads(ready).get("event") != "ready":
            raise RuntimeError("receiver did not start")
        drain = threading.Thread(target=receiver.stdout.read, daemon=True)
        drain.start()
        subprocess.run(
            [peer, "--home", "receiver", "token", "create", "--into", "in", "--link-file", "link"],
            cwd=root,
            stdout=subprocess.DEVNULL,
            timeout=30,
            check=True,
        )
        begin = time.monotonic()
        sender = start("sender", "send", source, "--to", "link", "--attempts", "1", "--timeout", "10m")
        answer, _ = sender.communicate(timeout=630)
        if sender.returncode or receiver.wait(timeout=630):
            raise RuntimeError("transfer failed")
        elapsed = round(1000 * (time.monotonic() - begin))
        drain.join()
        reply = json.loads(answer.splitlines()[-1])
        if (
            not reply.get("ok")
            or reply["items"]["counts"] != {"saved": expected["items"]}
            or "direct" not in reply["path"]
            or net.digest(root / "in" / name) != expected
        ):
            raise RuntimeError("missing direct path, saved receipt or matching files")
        for profiler in profilers:
            if profiler.wait(timeout=120):
                raise RuntimeError("profiler failed")
        cpu = {}
        for role, process in procs.items():
            if sleepy:
                if not (out / f"{role}.sleepy").stat().st_size:
                    raise RuntimeError("empty stack profile")
                cpu[role] = windows_ms(process)
            else:
                tree = subprocess.check_output(
                    ["gprofng", "display", "text", "-calltree", out / f"{role}.er"],
                    env=os.environ | {"LC_ALL": "C"},
                    text=True,
                )
                cpu[role] = cpu_ms(tree, peer)
        return {"workload": name, "files": expected["items"], "elapsed_ms": elapsed, "cpu_ms": cpu}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--peer", type=Path, required=True, help="release build with line tables")
    parser.add_argument("--out", type=Path, required=True, help="new private folder for profiles")
    parser.add_argument("--sleepy", type=Path, help="Very Sleepy executable on Windows")
    parser.add_argument("--smoke", action="store_true", help="check the setup with just 64 MiB")
    args = parser.parse_args()
    if sys.platform not in ("win32", "linux") or bool(args.sleepy) != (os.name == "nt"):
        parser.error("use gprofng on Linux or supply --sleepy on Windows")
    peer = args.peer.resolve(strict=True)
    sleepy = args.sleepy.resolve(strict=True) if args.sleepy else None
    out = args.out.resolve()
    out.mkdir(mode=0o700)
    net.INPUTS.update(folder=(1000, 3 * net.MIB, 0), smoke=(1, 64 * net.MIB, 0))
    for name in ("smoke",) if args.smoke else ("large", "folder"):
        print(json.dumps(profile(peer, out, name, sleepy)), flush=True)


if __name__ == "__main__":
    main()
