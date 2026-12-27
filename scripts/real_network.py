"""Measure PeerDrop between this computer and another one on the same network.

    python scripts/real_network.py HOST --here peerdrop.exe --there bin/peerdrop --work DIR > lan.csv

HOST is a name for `ssh`, or `-` for this computer. Both need Python 3.11 and the
same build of the command. The other computer runs `serve`. This one sends to it
and fetches from it, so only the other one has to accept connections. Each sample
is a fresh `serve` and a fresh home, over `local_only`, so neither a VPN nor a
relay can carry it. A sample counts only if the receiver holds exactly what was
sent. The CSV has no address, name of a computer or link.

The time is from the start of `send` or `fetch` to its exit, when all is saved.
The memory is the peak resident size of each process. `--large GIB` kills both
programs in the middle of one large file and goes on with it.
See docs/benchmarks/real-network.md.
"""

import argparse
import csv
import hashlib
import json
import os
import random
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

MIB = 1 << 20
# Folder name: (files, bytes of each, empty folders)
INPUTS = {
    "large": (1, 1024 * MIB, 0),
    "tiny": (10_000, 1024, 0),
    "tree-25k": (0, 0, 25_000),
    "tree-250k": (0, 0, 249_000),
    "desktop": (64, 8 * MIB, 0),
    "phone": (2_000, 128 << 10, 0),
}
# What each sample sends. Two names are two senders at the same time.
SAMPLES = {
    "large": ["large"],
    "tiny": ["tiny"],
    "tree-25k": ["tree-25k"],
    "tree-250k": ["tree-250k"],
    "desktop": ["desktop"],
    "phone": ["phone"],
    "together": ["desktop", "phone"],
}


def make(folder: Path, name: str, gib: int = 0):
    """Random content that no peer can compress, the same on every computer."""
    files, size, folders = (1, gib << 30, 0) if gib else INPUTS[name]
    stream = random.Random(name)
    for n in range(folders):
        (folder / f"{n // 500:03}" / f"{n:06}").mkdir(parents=True)
    for n in range(files):
        path = folder / f"{n // 500:03}" / f"{n:06}.bin"
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("wb") as file:
            for at in range(0, size, MIB):
                file.write(stream.randbytes(min(MIB, size - at)))


def digest(folder: Path) -> dict:
    """Every path below the folder with its content."""
    whole, count = hashlib.sha256(), 0
    for base, folders, files in os.walk(folder):
        folders.sort()
        here = Path(base)
        for name in sorted(files):
            with (here / name).open("rb") as file:
                content = hashlib.file_digest(file, "sha256").hexdigest()
            whole.update(f"{(here / name).relative_to(folder).as_posix()} {content}\n".encode())
        if not folders and not files:
            whole.update(f"{here.relative_to(folder).as_posix()}/\n".encode())
        count += len(files) + (not folders and not files)
    return {"items": count, "digest": whole.hexdigest()}


def peak_mib(process: subprocess.Popen) -> float:
    """The most memory a process held. On Unix, ask before it ends."""
    if os.name == "nt":
        import ctypes
        from ctypes import wintypes

        class Counters(ctypes.Structure):
            _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD)] + [
                (f"n{n}", ctypes.c_size_t) for n in range(8)
            ]

        counters = Counters(cb=ctypes.sizeof(Counters))
        info = ctypes.windll.kernel32.K32GetProcessMemoryInfo
        info.argtypes = [wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD]
        if not info(int(process._handle), ctypes.byref(counters), counters.cb):  # ty: ignore[missing-attribute]
            raise ctypes.WinError()
        return counters.n0 / MIB
    for line in Path(f"/proc/{process.pid}/status").read_text().splitlines():
        if line.startswith("VmHWM"):
            return int(line.split()[1]) / 1024
    raise RuntimeError("no VmHWM")


def finish(process: subprocess.Popen) -> tuple[str, float]:
    """The output of a command that ends by itself, and its peak memory."""
    if os.name == "nt":
        out, _ = process.communicate()
        return out, peak_mib(process)
    assert process.stdout
    out = process.stdout.read()
    _, status, usage = os.wait4(process.pid, 0)
    process.returncode = os.waitstatus_to_exitcode(status)
    return out, usage.ru_maxrss / 1024


class Side:
    """One computer. Runs from a line of JSON on stdin, so that ssh can reach it."""

    def __init__(self, exe: str, root: str):
        self.exe, self.root = str(Path(exe).resolve()), Path(root)
        self.serving: subprocess.Popen | None = None
        self.running = {}

    def do(self, job: dict):
        return getattr(self, job.pop("do"))(**job)

    def prepare(self, name, gib=0):
        folder = self.root / "out" / name
        if not folder.exists():
            make(folder, name, gib)
        return digest(folder)

    def serve(self, shares=(), fresh=True):
        # Started again, it takes the port that it had, so the links still work.
        if fresh:
            self.clean()
        (self.root / "in").mkdir(parents=True, exist_ok=True)
        self.serving = subprocess.Popen(
            [self.exe, "--home", "r", "serve", "--route-policy", "local_only"],
            cwd=self.root,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
        )
        assert self.serving.stdout
        if json.loads(self.serving.stdout.readline()).get("event") != "ready":
            raise RuntimeError("serve is not ready")
        threading.Thread(target=self.serving.stdout.read, daemon=True).start()
        if fresh:
            for name in shares or [""]:
                allow = ["--share", f"out/{name}"] if name else ["--into", "in"]
                subprocess.run(
                    [self.exe, "--home", "r", "token", "create", *allow, "--link-file", f"link-{name}"],
                    cwd=self.root,
                    check=True,
                    stdout=subprocess.DEVNULL,
                    timeout=60,
                )

    def served(self):
        """Ends the server, and says the most memory it held."""
        assert self.serving
        peak = peak_mib(self.serving)
        self.serving.kill()
        self.serving.wait()
        return peak

    def got(self):
        return {n.name: digest(n) for n in (self.root / "in").iterdir() if not n.name.startswith(".")}

    def quiet(self):
        """Waits for other work on this computer to end, for at most an hour. Says if it did."""
        for _ in range(360):
            if os.name == "nt" or os.getloadavg()[0] < 1.5:
                return True
            time.sleep(10)
        return False

    def held(self):
        """The bytes that arrived so far, finished or not."""
        total = 0
        for base, _, files in os.walk(self.root / "in"):
            for name in files:
                try:
                    total += os.stat(os.path.join(base, name)).st_size
                except FileNotFoundError:
                    pass
        return total

    def command(self, name, *args):
        return subprocess.Popen(
            [self.exe, "--home", f"s-{name}", *args, "--attempts", "1", "--timeout", "4h"],
            cwd=self.root,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        )

    def start(self, way, name):
        what = (
            ["send", f"out/{name}", "--to", "link-"]
            if way == "send"
            else ["fetch", "--from", f"link-{name}", "--into", "in"]
        )
        self.running[name] = self.command(name, *what, "--route-policy", "local_only", "--id", name)

    def move(self, way, names):
        """Sends or fetches all at the same time, each as a peer of its own."""
        rows = [None] * len(names)

        def one(n, name):
            start = time.perf_counter()
            self.start(way, name)
            rows[n] = self.reply(name, self.running[name], start)

        threads = [threading.Thread(target=one, args=pair) for pair in enumerate(names)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        return rows

    def reply(self, name, process, start):
        out, peak = finish(process)
        seconds = time.perf_counter() - start
        reply = json.loads(out.strip().splitlines()[-1])
        if not reply["ok"]:
            # For the person who measures: it can name an address, so it stays out of the table.
            print(f"{name}: {json.dumps(reply)}", file=sys.stderr, flush=True)
        return {
            "input": name,
            "seconds": seconds,
            "peak": peak,
            "ok": reply["ok"],
            "reason": reply.get("reason", ""),
            "counts": reply.get("items", {}).get("counts", {}),
            "route": "direct" if "direct" in (reply.get("path") or {}) else "other",
        }

    def kill(self, name):
        peak = peak_mib(self.running[name])
        self.running[name].kill()
        self.running[name].wait()
        return peak

    def retry(self, way, name):
        """Goes on after the program died. Only the receiver knows what arrived, so a send asks first."""
        start = time.perf_counter()
        if way == "send":
            check = [self.exe, "--home", f"s-{name}", "check", name]
            said = subprocess.run(check, cwd=self.root, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
            print(f"{name}: check said {said.stdout.strip()}", file=sys.stderr, flush=True)
        # A receiver that died cannot say whether it saved the file. The table shows if a second copy came.
        copy = ["--accept-copy"] if way == "send" else []
        return self.reply(name, self.command(name, "retry", name, *copy), start)

    def clean(self, everything=False):
        for name in ["in", "r", "s-*", *(["out"] if everything else [])]:
            for path in self.root.glob(name):
                shutil.rmtree(path, ignore_errors=True)
        for path in self.root.glob("link-*"):
            path.unlink()


def answer(exe, root):
    side = Side(exe, root)
    for line in sys.stdin:
        print(json.dumps(side.do(json.loads(line))), flush=True)
    if side.serving:
        side.serving.kill()


class Far:
    """The same jobs, on the other computer."""

    def __init__(self, host, exe, root):
        self.host, self.root = host, root
        python, script = [sys.executable], __file__
        if host == "-":
            Path(root).mkdir(parents=True, exist_ok=True)
        else:
            python, script = ["ssh", "-o", "BatchMode=yes", host, "python3"], f"{root}/real_network.py"
            subprocess.run(["ssh", "-o", "BatchMode=yes", host, "mkdir", "-p", root], check=True)
            subprocess.run(["scp", "-q", __file__, f"{host}:{script}"], check=True)
        self.process = subprocess.Popen(
            [*python, script, "--answer", exe, root], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
        )

    def link(self, name, folder):
        """Copies a link without reading it."""
        file = f"{self.root}/link-{name}"
        if self.host == "-":
            shutil.copy(file, folder)
        else:
            subprocess.run(["scp", "-q", f"{self.host}:{file}", str(folder)], check=True)

    def do(self, job):
        assert self.process.stdin and self.process.stdout
        self.process.stdin.write(json.dumps(job) + "\n")
        self.process.stdin.flush()
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError(f"{job['do']} failed on the other computer")
        return json.loads(line)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("host", nargs="?")
    parser.add_argument("--here", help="the command on this computer")
    parser.add_argument("--there", help="the command on the other one, from the home folder")
    parser.add_argument("--work", type=Path, help="an empty folder here for the inputs")
    parser.add_argument("--far-work", default="peerdrop-real-network", help="the same on the other one")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--only", nargs="+", choices=SAMPLES, default=list(SAMPLES))
    parser.add_argument("--ways", nargs="+", choices=["send", "fetch"], default=["send", "fetch"])
    parser.add_argument("--large", type=int, metavar="GIB", help="only cut one file of this size in the middle")
    parser.add_argument("--answer", nargs=2, help=argparse.SUPPRESS)
    options = parser.parse_args()
    if options.answer:
        return answer(*options.answer)
    if not (options.host and options.here and options.there and options.work):
        parser.error("name HOST, --here, --there and --work")

    options.work.mkdir(parents=True, exist_ok=True)
    here = Side(options.here, str(options.work.resolve()))
    far = Far(options.host, options.there, options.far_work)
    table = csv.writer(sys.stdout, lineterminator="\n")
    table.writerow(["way", "sample", "run", "input", "seconds", "here_mib", "there_mib", "route", "note"])

    def row(way, sample, run, reply, server, want, got, note=""):
        good = reply["ok"] and reply["counts"] == {"saved": want["items"]} and got == want
        if not good:
            note = f"FAILED {reply['reason']} {note}".strip()
        numbers = [f"{reply['seconds']:.3f}", f"{reply['peak']:.1f}", f"{server:.1f}"]
        table.writerow([way, sample, run, reply["input"], *numbers, reply["route"], note])
        sys.stdout.flush()
        return good

    def serve(way, names):
        shares = names if way == "fetch" else []
        if not far.do({"do": "quiet"}):
            raise RuntimeError("the other computer is too busy to measure")
        here.do({"do": "clean"})
        far.do({"do": "serve", "shares": shares})
        for name in shares or [""]:
            far.link(name, here.root)

    fine = True
    for side in (here, far):
        side.do({"do": "clean", "everything": True})
    try:
        for way in options.ways if options.large else []:
            fine &= cut(options.large, way, here, far, serve, row)
        if options.large:
            return 0 if fine else 1
        needed = sorted({name for sample in options.only for name in SAMPLES[sample]})
        want = {
            way: {name: (here if way == "send" else far).do({"do": "prepare", "name": name}) for name in needed}
            for way in options.ways
        }
        for run in range(1, options.runs + 1):
            for sample in options.only:
                # The way that goes first changes with each run.
                for way in options.ways if run % 2 else options.ways[::-1]:
                    names = SAMPLES[sample]
                    serve(way, names)
                    replies = here.do({"do": "move", "way": way, "names": names})
                    server = far.do({"do": "served"})
                    got = (far if way == "send" else here).do({"do": "got"})
                    for reply in replies:
                        name = reply["input"]
                        fine &= row(way, sample, run, reply, server, want[way][name], got.get(name))
    finally:
        here.do({"do": "clean", "everything": True})
        far.do({"do": "clean", "everything": True})
    return 0 if fine else 1


def cut(gib, way, here, far, serve, row):
    """One file. Both programs are killed in the middle, then started again."""
    source, target = (here, far) if way == "send" else (far, here)
    want = source.do({"do": "prepare", "name": "huge", "gib": gib})
    serve(way, ["huge"])
    start = time.perf_counter()
    here.do({"do": "start", "way": way, "name": "huge"})
    while target.do({"do": "held"}) < gib << 29:
        if time.perf_counter() - start > 4 * 3600:
            raise RuntimeError("not half of it in four hours")
        time.sleep(1)
    first = time.perf_counter() - start
    peaks = here.do({"do": "kill", "name": "huge"}), far.do({"do": "served"})
    kept = target.do({"do": "held"})
    far.do({"do": "serve", "fresh": False})
    reply = here.do({"do": "retry", "way": way, "name": "huge"})
    reply["peak"] = max(reply["peak"], peaks[0])
    server = max(far.do({"do": "served"}), peaks[1])
    got = target.do({"do": "got"})
    here.do({"do": "clean", "everything": True})
    far.do({"do": "clean", "everything": True})
    note = f"cut after {first:.0f} s with {kept} bytes held"
    return row(way, f"cut-{gib}-gib", 1, reply, server, want, got.get("huge"), note)


if __name__ == "__main__":
    sys.exit(main())
