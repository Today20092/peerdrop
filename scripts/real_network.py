"""Measure PeerDrop between this computer and another one on the same network.

    python scripts/real_network.py HOST --here peerdrop.exe --there bin/peerdrop --work DIR > lan.csv
    uv run --project interop/python python scripts/real_network.py HOST --here peerdrop.exe --there bin/peerdrop --report DIR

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

Instead of --work, --report runs the five long-distance workloads in temporary
folders, or with --short a small set that also interrupts a transfer. Only this
mode accepts --route-policy. See docs/benchmarks/long-distance.md.
"""

import argparse
import csv
import hashlib
import json
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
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

# One run of each distinct workload in long-distance.md. No simulated network.
WORKLOADS = [("send", 1, 400), ("send", 1, 200), ("send", 1, 60), ("send", 24, 10), ("fetch", 1, 200)]
# For a slow way, such as a public relay: 40 MiB in all. `retry` goes on with a
# send that was killed in the middle.
SHORT = [("send", 1, 8192), ("send", 1000, 8), ("fetch", 1, 8192), ("retry", 1, 16384)]
SETS = {"file_mib": WORKLOADS, "file_kib": SHORT}
SYSTEMS = {"win32": "windows", "darwin": "macos", "linux": "linux", "android": "android"}
for operation, files, mib in WORKLOADS:
    INPUTS[f"{operation}-{mib}"] = (files, mib * MIB, 0)
for operation, files, kib in SHORT:
    INPUTS[f"{operation}-{files}x{kib}k"] = (files, kib << 10, 0)

# The other computer gets this file over ssh's input, so nothing is left there and
# its shell can be a Unix one, cmd or PowerShell. The paths come the same way: each
# of these shells would change some of them, and `clean` deletes below one.
BOOT = (
    "import json, sys; i = sys.stdin.buffer; sys.argv += json.loads(i.readline()); "
    "exec(compile(i.read(int(i.readline())), 'peer', 'exec'))"
)


def encode(report: dict) -> bytes:
    """Only these fields and values may appear, including in a contributed file."""
    if not (
        report.keys() == {"client", "server", "version", "client_sha256", "server_sha256", "contract_blake3", "samples"}
        and report["client"] in SYSTEMS.values()
        and report["server"] in SYSTEMS.values()
        and re.fullmatch(r"[0-9]{1,4}\.[0-9]{1,4}\.[0-9]{1,4}", report["version"])
        and all(
            isinstance(report[key], str) and re.fullmatch(r"[0-9a-f]{64}", report[key])
            for key in ("client_sha256", "server_sha256", "contract_blake3")
        )
        and isinstance(report["samples"], list)
        and all(isinstance(row, dict) for row in report["samples"])
    ):
        raise ValueError("invalid measurement header")
    unit = "file_kib" if len(report["samples"]) == len(SHORT) else "file_mib"
    if len(report["samples"]) != len(SETS[unit]):
        raise ValueError("invalid measurement header")
    for row, workload in zip(report["samples"], SETS[unit], strict=True):
        numbers = {"files", unit, "elapsed_ms", "rtt_ms", "client_sent", "client_lost"}
        if workload[0] == "retry":
            numbers.add("resumed_bytes")
        if not (
            row.keys() == numbers | {"operation", "way"}
            and (row["operation"], row["files"], row[unit]) == workload
            and row["way"] in ("direct", "relay", "volunteer_relay")
            and all(type(row[k]) is int and 0 <= row[k] < 2**64 for k in numbers)
            and row["elapsed_ms"] > 0
            and 0 < row["client_sent"] >= row["client_lost"]
            and 0 < row.get("resumed_bytes", 1) < row["files"] * row[unit] * (1024 if unit == "file_kib" else MIB)
        ):
            raise ValueError("invalid measurement")
    return (json.dumps(report, sort_keys=True, indent=2) + "\n").encode()


def report_name(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()[:16] + ".json"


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

    def system(self):
        version = subprocess.check_output([self.exe, "--version"], text=True).strip()
        with Path(self.exe).open("rb") as file:
            build = hashlib.file_digest(file, "sha256").hexdigest()
        return SYSTEMS[sys.platform], version.removeprefix("peerdrop "), build

    def serve(self, shares=(), fresh=True, policy="local_only"):
        # Started again, it takes the port that it had, so the links still work.
        if fresh:
            self.clean()
        (self.root / "in").mkdir(parents=True, exist_ok=True)
        self.serving = subprocess.Popen(
            [self.exe, "--home", "r", "serve", "--route-policy", policy],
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
        self.stop()
        return peak

    def stop(self):
        if self.serving:
            self.serving.kill()
            self.serving.wait()
            self.serving = None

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

    def start(self, way, name, policy="local_only", *extra):
        what = (
            ["send", f"out/{name}", "--to", "link-"]
            if way == "send"
            else ["fetch", "--from", f"link-{name}", "--into", "in"]
        )
        self.running[name] = self.command(name, *what, "--route-policy", policy, "--id", name, *extra)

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
    if root == "-":
        with tempfile.TemporaryDirectory(prefix="peerdrop-") as folder:
            print(Path(folder).as_posix(), flush=True)
            return answer(exe, folder)
    Path(root).mkdir(parents=True, exist_ok=True)
    side = Side(exe, root)
    try:
        for line in sys.stdin:
            print(json.dumps(side.do(json.loads(line))), flush=True)
    finally:
        side.stop()


class Far:
    """The same jobs, on the other computer."""

    def __init__(self, host, exe, root, python="python3"):
        self.host, self.root = host, root
        if host == "-":
            command = [sys.executable, "-c", BOOT]
        else:
            # Double quotes mean the same to sh, cmd and PowerShell.
            command = ["ssh", "-o", "BatchMode=yes", host, f'{python} -c "{BOOT}"']
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert self.process.stdin and self.process.stdout
        source = Path(__file__).read_bytes()
        start = json.dumps(["--answer", exe, root]).encode() + b"\n%d\n" % len(source)
        self.process.stdin.buffer.write(start + source)  # ty: ignore[missing-attribute]
        self.process.stdin.flush()
        if root == "-":
            self.root = self.process.stdout.readline().strip()
            if not self.root:
                raise RuntimeError("the other computer did not start")

    def link(self, name, folder):
        """Copies a link without reading it."""
        file = f"{self.root}/link-{name}"
        if self.host == "-":
            shutil.copy(file, folder)
        else:
            subprocess.run(["scp", "-q", "-o", "BatchMode=yes", f"{self.host}:{file}", str(folder)], check=True)

    def do(self, job):
        assert self.process.stdin and self.process.stdout
        self.process.stdin.write(json.dumps(job) + "\n")
        self.process.stdin.flush()
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError(f"{job['do']} failed on the other computer")
        return json.loads(line)


def interrupt(here: Side, policy, name, size, rate):
    """Kills a send that is about half done. `rate` has to be below what the way
    can carry: the sender counts what still waits in its own buffers.

    The length of the file at the receiver does not say how much arrived: ranges
    (section 7.4) make it long at once.
    """
    trace = here.root / f"{name}-first.jsonl"
    kib = max(1, rate >> 10)
    limit = max(1800, (size >> 10) // kib)  # at that rate, three times what a third of it takes
    here.start("send", name, policy, "--max-rate", f"{kib}K", "--trace-out", str(trace))
    process = here.running[name]
    start = time.perf_counter()
    try:
        done = 0
        while done < size // 3:
            if process.poll() is not None or time.perf_counter() - start > limit:
                raise RuntimeError(f"{name} was not interrupted in the middle")
            time.sleep(0.2)
            lines = trace.read_text("utf-8").splitlines(keepends=True) if trace.exists() else []
            events = [json.loads(line) for line in lines if line.endswith("\n")]
            done = max((e["done"] for e in events if e["event"] == "progress"), default=0)
    finally:
        process.kill()
        process.communicate()


def measure(here: Side, far: Far, policy, operation, files, size, unit="file_mib", rate=2 * MIB):
    name = f"{operation}-{size}" if unit == "file_mib" else f"{operation}-{files}x{size}k"
    sending = operation != "fetch"
    source, target = (here, far) if sending else (far, here)
    for side in (here, far):
        side.do({"do": "clean", "everything": True})
    want = source.do({"do": "prepare", "name": name})
    far.do({"do": "serve", "shares": [] if sending else [name], "policy": policy})
    far.link("" if sending else name, here.root)
    trace = here.root / f"{name}.jsonl"
    if operation == "retry":
        interrupt(here, policy, name, size << 10, rate)
    start = time.perf_counter()
    if operation == "retry":
        process = here.command(name, "retry", name, "--trace-out", str(trace))
    else:
        here.start(operation, name, policy, "--trace-out", str(trace))
        process = here.running[name]
    with process:
        out, _ = process.communicate()
    elapsed = time.perf_counter() - start
    far.do({"do": "stop"})
    if process.returncode:
        raise RuntimeError(f"{name} failed (exit {process.returncode})")
    reply = json.loads(out.strip().splitlines()[-1])
    if not reply["ok"] or reply["items"]["counts"] != {"saved": files} or target.do({"do": "got"}) != {name: want}:
        raise RuntimeError(f"{name} did not save exactly the generated files")
    path = reply.get("path") or {}
    if "direct" in path:
        way = "direct"
    elif "relay" in path:
        way = "volunteer_relay" if reply.get("volunteer_relay") else "relay"
    else:
        raise RuntimeError("no measured route")
    events = {e["event"]: e for e in map(json.loads, trace.read_text("utf-8").splitlines())}
    packets = events.get("packets")
    if not packets or "rtt_ms" not in packets:
        raise RuntimeError("missing packet or round-trip measurements; use the current CLI build")
    resumed = {"resumed_bytes": reply.get("resumed_bytes", 0)} if operation == "retry" else {}
    return resumed | {
        "operation": operation,
        "files": files,
        unit: size,
        "way": way,
        "elapsed_ms": round(elapsed * 1000),
        "rtt_ms": packets["rtt_ms"],
        "client_sent": packets["sent"],
        "client_lost": packets["lost"],
    }


def contribute(options):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "interop/python"))
    import kit

    unit = "file_kib" if options.short else "file_mib"
    far = Far(options.host, options.there, "-", options.there_python or "uv run --no-project python")
    with tempfile.TemporaryDirectory(prefix="peerdrop-") as folder, far.process:
        here = Side(options.here, folder)
        client, version, client_sha256 = here.system()
        server, other, server_sha256 = far.do({"do": "system"})
        if other != version:
            raise RuntimeError("both computers need the same PeerDrop version")
        policy = options.route_policy or "local_only"
        samples, rate = [], 2 * MIB
        for operation, files, size in SETS[unit]:
            row = measure(here, far, policy, operation, files, size, unit, rate)
            samples.append(row)
            moved = files * size * (1024 if unit == "file_kib" else MIB)
            if operation == "send":  # a fetch uses the other direction
                rate = min(rate, moved * 1000 // row["elapsed_ms"] // 2)
        data = encode(
            {
                "client": client,
                "server": server,
                "version": version,
                "client_sha256": client_sha256,
                "server_sha256": server_sha256,
                "contract_blake3": kit.contract(),
                "samples": samples,
            }
        )
    options.report.mkdir(parents=True, exist_ok=True)
    result = options.report / report_name(data)
    with result.open("xb") as file:
        file.write(data)
    print(result)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("host", nargs="?")
    parser.add_argument("--here", help="the command on this computer")
    parser.add_argument("--there", help="the command on the other one, from the home folder")
    parser.add_argument("--work", type=Path, help="an empty folder here for the inputs")
    parser.add_argument("--report", type=Path, metavar="DIR", help="write one shareable measurement in DIR")
    parser.add_argument("--route-policy", choices=["local_only", "direct_only", "auto"], help="for --report only")
    parser.add_argument("--short", action="store_true", help="for --report: 40 MiB in all, and one interrupted send")
    parser.add_argument("--there-python", metavar="COMMAND", help="how the other one starts Python 3.11 or newer")
    parser.add_argument("--far-work", default="peerdrop-real-network", help="the same on the other one")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--only", nargs="+", choices=SAMPLES, default=list(SAMPLES))
    parser.add_argument("--ways", nargs="+", choices=["send", "fetch"], default=["send", "fetch"])
    parser.add_argument("--large", type=int, metavar="GIB", help="only cut one file of this size in the middle")
    parser.add_argument("--answer", nargs=2, help=argparse.SUPPRESS)
    options = parser.parse_args()
    if options.answer:
        return answer(*options.answer)
    if options.report:
        if not (options.host and options.here and options.there) or options.host.startswith("-") or options.work:
            parser.error("--report needs an SSH host, --here and --there, with no --work")
        return contribute(options)
    if options.route_policy or options.short:
        parser.error("--route-policy and --short require --report")
    if not (options.host and options.here and options.there and options.work):
        parser.error("name HOST, --here, --there and --work")

    options.work.mkdir(parents=True, exist_ok=True)
    here = Side(options.here, str(options.work.resolve()))
    far = Far(options.host, options.there, options.far_work, options.there_python or "python3")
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
