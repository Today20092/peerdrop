"""wormhole_crate.py - Exchange files between peerdrop-wormhole and the real Python program, on this computer only.

cargo build -p peerdrop-wormhole --example wormhole
uv run --no-project python interop/studies/wormhole_crate.py PATH_OF_THE_EXAMPLE FOLDER_OF_THE_WORMHOLE_ENVIRONMENT
"""

import sys

if __name__ == "__main__" and ({"-h", "--help"}.intersection(sys.argv[1:]) or len(sys.argv) != 3):
    print(__doc__)
    raise SystemExit(0)

from contextlib import contextmanager
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import queue
import re
import socket
from subprocess import DEVNULL, PIPE, STDOUT, Popen
from tempfile import TemporaryDirectory
import threading
import time

SMALL = {"sample.bin": bytes(range(256)) * 65}
TREE = {"tree/a.txt": b"hello", "tree/deep/b.bin": bytes(range(256)) * 4000, "tree/empty.txt": b""}
EMPTY = {"empty.bin": b""}
LARGE = 400 * 1024 * 1024
WAIT = 20
CODE = re.compile(r"code is: (\d+-\S+)")


class Program:
    """A running program whose output is read line by line, by a thread, so nothing blocks for good."""

    def __init__(self, args, folder):
        environment = dict(os.environ, PYTHONUNBUFFERED="1", PYTHONUTF8="1", WORMHOLE_QR="0")
        self.process = Popen(
            [str(a) for a in args], cwd=folder, stdin=PIPE, stdout=PIPE, stderr=STDOUT, text=True, env=environment
        )
        self.lines, self.seen = queue.Queue(), []
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        for line in self.process.stdout:
            self.lines.put(line)
        self.lines.put(None)

    def until(self, wanted):
        """The first result of `wanted(line)` that is true; None when the program ends without one."""
        end = time.monotonic() + WAIT
        while (line := self.lines.get(timeout=max(0.01, end - time.monotonic()))) is not None:
            self.seen.append(line)
            if found := wanted(line):
                return found
        return None

    def type(self, line):
        self.process.stdin.write(line + "\n")
        self.process.stdin.flush()

    def end(self):
        self.until(lambda _: False)
        return self.process.wait(WAIT)

    def stop(self):
        if self.process.poll() is None:
            self.process.kill()
        self.process.wait(WAIT)


@contextmanager
def programs():
    started = []

    def start(args, folder):
        started.append(Program(args, folder))
        return started[-1]

    try:
        yield start
    except BaseException:
        for program in started:
            print(program.process.args[0], program.seen, file=sys.stderr)
        raise
    finally:
        for program in started:
            program.stop()


def free_port():
    with socket.create_server(("127.0.0.1", 0)) as server:
        return server.getsockname()[1]


@contextmanager
def service(python, name, folder):
    port = free_port()
    # `python -m twisted`, not twist.exe, which starts a second process.
    args = [python, "-m", "twisted", name, f"--port=tcp:{port}:interface=127.0.0.1"]
    process = Popen([str(a) for a in args], cwd=folder, stdin=DEVNULL, stdout=DEVNULL, stderr=DEVNULL)
    try:
        for _ in range(400):
            try:
                socket.create_connection(("127.0.0.1", port), timeout=1).close()
                break
            except OSError:
                assert process.poll() is None, name
                time.sleep(0.05)
        yield port
    finally:
        process.kill()
        process.wait(WAIT)


def write(folder, files):
    for name, data in files.items():
        path = folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)


def read(folder):
    return {p.relative_to(folder).as_posix(): p.read_bytes() for p in folder.rglob("*") if p.is_file()}


def last(program):
    """What the example said at its end."""
    return json.loads(program.seen[-1])


class Lab:
    def __init__(self, root, ours, python, mailbox, relay):
        self.root, self.url, self.relay = root, f"ws://127.0.0.1:{mailbox}/v1", f"127.0.0.1:{relay}"
        self.ours = ours
        helper = f"tcp:{self.relay}"
        self.real = [python, "-m", "wormhole", "--relay-url", self.url, "--transit-helper", helper]

    def folder(self, case):
        folder = self.root / case
        for name in ("from", "to", "staging"):
            (folder / name).mkdir(parents=True)
        return folder

    def example(self, route, *rest):
        return [self.ours, self.url, self.relay if route == "relay" else route, *rest]

    def real_code(self, program):
        code = program.until(lambda line: CODE.search(line))
        assert code, program.seen
        return code[1]

    def our_code(self, program):
        code = program.until(lambda line: json.loads(line).get("code"))
        assert code, program.seen
        return code

    def upload(self, start, case, files, what, route="relay", answer="y"):
        """The crate sends and the real program receives."""
        at = self.folder(case)
        write(at / "from", files)
        sender = start(self.example(route, "send", at / "from" / what), at)
        code = self.our_code(sender)
        receiver = start([*self.real, "receive", "--hide-progress", "--no-listen"], at / "to")
        receiver.type(code)
        receiver.type(answer)
        real, ours = receiver.end(), sender.end()
        assert ours == 0, sender.seen
        return real, last(sender), read(at / "to")

    def fetch(self, start, case, files, what, route="relay", change=lambda code: code):
        """The real program sends and the crate receives."""
        at = self.folder(case)
        write(at / "from", files)
        sender = start([*self.real, "send", "--hide-progress", "--no-listen", at / "from" / what], at)
        code = change(self.real_code(sender))
        receiver = start(self.example(route, "receive", at / "to", at / "staging"), at)
        receiver.type(code)
        ours, real = receiver.end(), sender.end()
        assert ours == 0, receiver.seen
        assert not list((at / "staging").iterdir()), "staging is not empty"
        return real, last(receiver), read(at / "to")


def moved(report, route):
    assert report["arrived"] and not report["error"], report
    assert report["path"].startswith("Relay" if route == "relay" else "Direct"), report


def run(ours, environment):
    python = environment / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
    rows = []
    # The system may hold a file for a moment after its program is killed.
    with TemporaryDirectory(ignore_cleanup_errors=True) as folder:
        root = Path(folder)
        with (
            service(python, "wormhole-mailbox", root) as mailbox,
            service(python, "transitrelay", root) as relay,
        ):
            lab = Lab(root, ours, python, mailbox, relay)

            def done(case, **observed):
                rows.append({"case": case, **observed})
                print(json.dumps(rows[-1]), file=sys.stderr)

            kinds = (("file", SMALL, "sample.bin"), ("folder", TREE, "tree"), ("empty-file", EMPTY, "empty.bin"))
            for kind, files, what in kinds:
                for route in ("relay", "direct"):
                    for way in ("upload", "fetch"):
                        case = f"{way}-{kind}-{route}"
                        with programs() as start:
                            real, report, got = getattr(lab, way)(start, case, files, what, route)
                        moved(report, route)
                        assert real == 0 and got == files, (case, real, list(got))
                        if way == "upload":
                            assert set(report["ends"]) == {"Received"}, report
                            # The real program gives a file the mode in the archive.
                            modes = [p.stat().st_mode & 0o600 for p in (root / case / "to").rglob("*") if p.is_file()]
                            assert set(modes) == {0o600}, "a received file is locked"
                        done(case, files=len(got), bytes=sum(map(len, got.values())), real_exit=real)

            with programs() as start:
                real, report, got = lab.upload(start, "upload-declined", SMALL, "sample.bin", answer="n")
            assert report["declined"] and not report["arrived"] and not got, report
            done("upload-declined", real_exit=real)

            with programs() as start:
                wrong = "{}-wrong-words".format
                real, report, got = lab.fetch(
                    start, "fetch-wrong-code", SMALL, "sample.bin", change=lambda c: wrong(c.split("-")[0])
                )
            assert report["error"] == "the code is wrong" and not got and real != 0, report
            done("fetch-wrong-code", real_exit=real)

            for way in ("upload", "fetch"):
                stopped(lab, way, done)
    return {
        "format": "peerdrop-wormhole-crate/1",
        "observed": datetime.now(timezone.utc).date().isoformat(),
        "scope": "loopback",
        "system": platform.system(),
        "runner_python": platform.python_version(),
        "magic_wormhole": "0.25.0",
        "observations": rows,
    }


def stopped(lab, way, done):
    """Either side stops a large transfer after the first bytes."""
    for who in ("crate", "real"):
        case = f"{way}-stopped-by-{who}"
        at = lab.folder(case)
        with open(at / "from" / "large.bin", "wb") as file:
            file.truncate(LARGE)
        with programs() as start:
            if way == "upload":
                ours = start(lab.example("relay", "send", at / "from" / "large.bin"), at)
                code = lab.our_code(ours)
                real = start([*lab.real, "receive", "--accept-file", "--hide-progress", "--no-listen"], at / "to")
                real.type(code)
            else:
                real = start([*lab.real, "send", "--hide-progress", "--no-listen", at / "from" / "large.bin"], at)
                code = lab.real_code(real)
                ours = start(lab.example("relay", "receive", at / "to", at / "staging"), at)
                ours.type(code)
            assert ours.until(lambda line: json.loads(line).get("moving")), ours.seen
            if who == "crate":
                ours.type("cancel")
            else:
                real.process.kill()
            began = time.monotonic()
            assert ours.end() == 0, ours.seen
            took = time.monotonic() - began
            real_exit = real.end()
        report = last(ours)
        assert not report["arrived"] and took < 30, (report, took)
        assert report["cancelled"] == (who == "crate"), report
        left = [p.name for p in (at / "to").rglob("*") if p.is_file()]
        # What the real program leaves behind is its own business.
        assert way == "upload" or not left, left
        done(case, error=report["error"], real_exit=real_exit, left=len(left))


if __name__ == "__main__":
    print(json.dumps(run(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()), indent=2))
