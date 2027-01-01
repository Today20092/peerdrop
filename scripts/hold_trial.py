"""Measures one large file through a holder, on this Windows computer only.

    python scripts/hold_trial.py FOLDER_OF_THE_EXAMPLES WORK_FOLDER BYTES [OUT.json]

It runs `hold`, `pair` and `share` from crates/peerdrop/examples as separate processes: the sender S,
the holder H and the recipient R. Build them as docs/benchmarks/hold.md says. It stops if one of them
listens anywhere but on the loopback address. WORK_FOLDER must not exist, and is deleted afterwards.
"""

import ctypes
import hashlib
import json
import os
import pathlib
import shutil
import subprocess
import sys
import threading
import time
from ctypes import wintypes

BLOCK = 1 << 24
EXAMPLES = pathlib.Path()  # main sets it
ENV = os.environ | {"PEERDROP_TEST_LOOPBACK": "1"}


class Memory(ctypes.Structure):
    _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD), ("peak", ctypes.c_size_t)]
    _fields_ += [(f"other{i}", ctypes.c_size_t) for i in range(7)]


class Counters(ctypes.Structure):
    _fields_ = [(name, ctypes.c_ulonglong) for name in ("reads", "writes", "others", "read", "written", "other")]


class Run:
    """One process of an example."""

    every: list["Run"] = []

    def __init__(self, name, *args):
        self.lines = []
        self.process = subprocess.Popen(
            [EXAMPLES / f"{name}.exe", *map(str, args)],
            stdout=subprocess.PIPE,
            stdin=subprocess.PIPE,
            text=True,
            env=ENV,
        )
        self.reading = threading.Thread(target=self._read, daemon=True)
        self.reading.start()
        Run.every.append(self)

    def _read(self):
        for line in self.process.stdout:  # ty: ignore[not-iterable]
            self.lines.append(json.loads(line))

    def said(self, field, within=60):
        """The first line that has this field."""
        end = time.monotonic() + within
        while time.monotonic() < end:
            for line in list(self.lines):
                if field in line:
                    return line
            if self.process.poll() is not None and not self.reading.is_alive():
                raise SystemExit(f"it ended without {field!r}: {self.lines}")
            time.sleep(0.02)
        raise SystemExit(f"no {field!r} in {within} s: {self.lines}")

    def link(self):
        link = self.said("link")["link"]
        only_loopback(self.process.pid)
        return link

    def ends(self):
        code = self.process.wait()
        self.reading.join()
        return code

    def kill(self):
        self.process.kill()
        self.ends()

    def used(self):
        """The peak of its memory, and how many bytes of files it read and wrote."""
        handle = wintypes.HANDLE(int(self.process._handle))  # ty: ignore[missing-attribute]
        memory, counters = Memory(cb=ctypes.sizeof(Memory)), Counters()
        kernel = ctypes.windll.kernel32
        if not kernel.K32GetProcessMemoryInfo(handle, ctypes.byref(memory), memory.cb):
            raise ctypes.WinError()
        if not kernel.GetProcessIoCounters(handle, ctypes.byref(counters)):
            raise ctypes.WinError()
        return {"peak_memory": memory.peak, "read": counters.read, "written": counters.written}


def only_loopback(pid):
    """Stops everything if this process can be reached from outside."""
    listed = subprocess.run(["netstat", "-ano"], capture_output=True, text=True, check=True).stdout
    rows = [line.split() for line in listed.splitlines()]
    here = [row for row in rows if row and row[-1] == str(pid) and (row[0] == "UDP" or "LISTENING" in row)]
    outside = [row[1] for row in here if not row[1].startswith(("127.0.0.1:", "[::1]:"))]
    if outside or not here:
        raise SystemExit(f"not on loopback only: {here}")
    print(f"process {pid} listens on", *(row[1] for row in here), file=sys.stderr)


def size(folder):
    """The bytes of all files below, also of one that is still open."""
    total = 0
    for at, _, names in os.walk(folder):
        for name in names:
            try:
                total += os.stat(os.path.join(at, name)).st_size
            except OSError:  # renamed or deleted meanwhile
                pass
    return total


class Disk:
    """The most bytes in each home while it runs."""

    def __init__(self, homes):
        self.homes, self.most, self.over = homes, dict.fromkeys(homes, 0), threading.Event()
        self.before = {name: size(home) for name, home in homes.items()}
        self.thread = threading.Thread(target=self._look, daemon=True)
        self.thread.start()

    def _look(self):
        while not self.over.wait(0.2):
            for name, home in self.homes.items():
                self.most[name] = max(self.most[name], size(home) - self.before[name])

    def end(self):
        self.over.set()
        self.thread.join()
        return self.most


def digest(path):
    hasher = hashlib.sha256()
    with path.open("rb") as file:
        while block := file.read(BLOCK):
            hasher.update(block)
    return hasher.hexdigest()


def generate(path, length):
    hasher = hashlib.sha256()
    with path.open("wb") as file:
        while length:
            block = os.urandom(min(BLOCK, length))
            file.write(block)
            hasher.update(block)
            length -= len(block)
    return hasher.hexdigest()


def pair(one, other):
    listening = Run("pair", one, "listen", "qr")
    link = listening.link()
    joining = Run("pair", other, "with", link)
    assert joining.ends() == 0
    listening.said("paired")
    listening.kill()


class Trial:
    def __init__(self, work, length):
        self.length = length
        self.homes = {name: work / name for name in "SHR"}
        s, h, r = self.homes.values()
        for one, other in ((r, s), (r, h), (h, s)):
            pair(one, other)
        self.source = work / "source" / "none"
        self.source.parent.mkdir()
        self.digest = generate(self.source, length)
        self.ids = {}
        self.holds()
        for name in "SR":
            run = Run("hold", self.homes[name], "keep", 1, "--local")
            self.ids[name] = run.said("id")["id"]
            only_loopback(run.process.pid)
            run.kill()
        choosing = Run("hold", r, "choose", self.ids["S"], self.holder.said("id")["id"], "--local")
        meeting = Run("hold", s, "meet", choosing.link(), "--local")
        assert meeting.ends() == 0 and choosing.ends() == 0
        self.used = {}

    def holds(self):
        self.holder = Run("hold", self.homes["H"], "keep", 1 << 40, "--local")
        self.to_h = self.holder.link()

    def count(self, name, run):
        """Adds what a process of this device used, once it ended."""
        used, all_of_it = run.used(), self.used.setdefault(name, {"peak_memory": 0, "read": 0, "written": 0})
        all_of_it["peak_memory"] = max(all_of_it["peak_memory"], used["peak_memory"])
        all_of_it["read"] += used["read"]
        all_of_it["written"] += used["written"]

    def reaches(self, folder, share, run):
        """Waits until this part of the file is in `folder`."""
        while size(folder) < self.length * share:
            assert run.process.poll() is None, run.lines
            time.sleep(0.01)

    def sends(self, *more, recipient=None):
        to = recipient or self.ids["R"]
        return Run("hold", self.homes["S"], "send", self.source, self.to_h, to, "--local", *more)

    def restarts_holder(self):
        self.holder.kill()
        self.count("H", self.holder)
        self.holds()

    def held(self, cut):
        uploads, inbox = self.homes["H"] / "state" / "uploads", self.homes["R"] / "in"
        told = {"attempts": 0}
        start = time.monotonic()
        sending = self.sends()
        if cut:
            self.reaches(uploads, 0.5, sending)
            sending.kill()
            told["attempts"] += 1
            told["cut_upload_at"] = size(uploads)
            self.count("S", sending)
            self.restarts_holder()
            sending = self.sends()
        while sending.ends() != 0:
            told["attempts"] += 1
            self.count("S", sending)
            assert told["attempts"] < 30, sending.lines
            time.sleep(1)
            sending = self.sends()
        told["attempts"] += 1
        told["seconds_to_disconnect"] = time.monotonic() - start
        self.count("S", sending)
        last = sending.lines[-1]
        assert (last["placement"], last["outcome"], last["may_disconnect"]) == ("held", "open", True), last
        # From here on no process of S runs.
        start = time.monotonic()
        if cut:
            self.restarts_holder()
        receiving = Run("hold", self.homes["R"], "receive", self.to_h, "--local", "--yes")
        if cut:
            self.reaches(inbox, 0.5, receiving)
            receiving.kill()
            told["cut_pickup_at"] = size(inbox)
            assert told["cut_pickup_at"] < self.length, "the file was there before the cut: use 60 MB or more"
            self.count("R", receiving)
            self.restarts_holder()
            receiving = Run("hold", self.homes["R"], "receive", self.to_h, "--local", "--yes")
        assert receiving.said("received", 1800)["received"] is True
        told["seconds_to_pick_up"] = time.monotonic() - start
        self.holder.said("outcome")
        receiving.kill()
        self.count("R", receiving)
        asking = Run("hold", self.homes["S"], "status", self.to_h, "--local")
        assert asking.ends() == 0 and asking.lines[-1]["outcome"] == "saved", asking.lines
        return told

    def direct(self, share):
        """R says yes once this share of the copy is at the holder."""
        receiving = Run("hold", self.homes["R"], "receive", self.to_h, "--local")
        to_r = receiving.link()
        start = time.monotonic()
        sending = self.sends("--direct", recipient=to_r)
        receiving.said("offer")
        if share:
            self.reaches(self.homes["H"] / "state" / "uploads", share, sending)
        told = {"at_the_holder_when_accepted": size(self.homes["H"] / "state" / "uploads")}
        receiving.process.stdin.write("yes\n")  # ty: ignore[missing-union-attribute]
        receiving.process.stdin.flush()  # ty: ignore[missing-union-attribute]
        assert sending.ends() == 0, sending.lines
        told["seconds_to_disconnect"] = time.monotonic() - start
        assert sending.lines[-1]["outcome"] == "saved", sending.lines
        assert receiving.said("received")["received"] is True
        receiving.kill()
        self.count("S", sending)
        self.count("R", receiving)
        return told

    def sender_hosted(self):
        """No holder: R fetches from S, which has to stay."""
        inbox = self.homes["R"] / "in"
        start = time.monotonic()
        sharing = Run("share", self.homes["S"] / "share", "open", self.source)
        fetching = Run("share", self.homes["R"] / "share", "fetch", sharing.link(), inbox)
        assert fetching.ends() == 0 and fetching.lines[-1] == {"arrived": True}, fetching.lines
        told = {"seconds_to_disconnect": time.monotonic() - start}
        sharing.kill()
        self.count("S", sharing)
        self.count("R", fetching)
        return told

    def case(self, name, act):
        # Another path is another delivery. Its bytes stay where they are.
        self.source = self.source.rename(self.source.with_name(name.replace(" ", "-")))
        self.used = {}
        disk = Disk(self.homes)
        told = act()
        extra = disk.end()
        self.holder.kill()
        self.count("H", self.holder)
        self.holds()
        inbox = self.homes["R"] / "in"
        files = [
            file
            for file in inbox.rglob("*")
            if file.is_file() and not any(part.startswith(".") for part in file.relative_to(inbox).parts)
        ]
        assert [file.name for file in files] == [self.source.name], files
        assert digest(files[0]) == self.digest, "another digest"
        files[0].unlink()
        left = size(self.homes["H"] / "state" / "uploads")
        assert left == 0, f"{left} bytes stayed at the holder"
        for device, used in self.used.items():
            used["peak_extra_disk"] = extra[device]
        result = {"case": name, **told, "one_file_with_the_digest": True, "devices": self.used}
        print(json.dumps(result), flush=True)
        return result


def main():
    global EXAMPLES
    examples, folder, count, *out = sys.argv[1:]
    EXAMPLES, work, length = pathlib.Path(examples).resolve(), pathlib.Path(folder).resolve(), int(count)
    work.mkdir(parents=True)
    try:
        trial = Trial(work, length)
        cases = [
            trial.case("held", lambda: trial.held(False)),
            trial.case("held and cut", lambda: trial.held(True)),
            trial.case("direct", lambda: trial.direct(0)),
            trial.case("direct at half", lambda: trial.direct(0.5)),
            trial.case("sender hosted", trial.sender_hosted),
        ]
        if out:
            text = json.dumps({"bytes": length, "cases": cases}, indent=2) + "\n"
            pathlib.Path(out[0]).write_text(text, "utf-8", newline="\n")
    finally:
        for run in Run.every:
            if run.process.poll() is None:
                run.process.kill()
                run.process.wait()
        shutil.rmtree(work)


main()
