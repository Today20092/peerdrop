"""Draft local adapter host. Generated items only. Requires a trusted test directory."""

from contextlib import contextmanager, ExitStack
from dataclasses import dataclass
from hashlib import sha256
import json
import os
from pathlib import Path
from queue import Empty, Queue
import re
import signal
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
from time import monotonic, sleep

if sys.platform == "win32":
    import ctypes
    from ctypes import wintypes
    import msvcrt

    class ThreadEntry(ctypes.Structure):
        _fields_ = [
            ("size", wintypes.DWORD),
            ("usage", wintypes.DWORD),
            ("thread", wintypes.DWORD),
            ("process", wintypes.DWORD),
            ("priority", wintypes.LONG),
            ("delta", wintypes.LONG),
            ("flags", wintypes.DWORD),
        ]

    class JobCounts(ctypes.Structure):
        _fields_ = [
            ("times", wintypes.LARGE_INTEGER * 4),
            ("faults", wintypes.DWORD),
            ("total", wintypes.DWORD),
            ("active", wintypes.DWORD),
            ("terminated", wintypes.DWORD),
        ]

    JOB_COUNTS = 1  # JobObjectBasicAccountingInformation
    CREATE_SUSPENDED = 0x4
    TH32CS_SNAPTHREAD = 0x4
    THREAD_SUSPEND_RESUME = 0x2
    PROCESS_TERMINATE, PROCESS_SET_QUOTA = 0x1, 0x100

    def system(name, result, *arguments):
        call = getattr(ctypes.WinDLL("kernel32", use_last_error=True), name)
        call.restype, call.argtypes = result, arguments
        return call

    BOOL, DWORD, HANDLE = wintypes.BOOL, wintypes.DWORD, wintypes.HANDLE
    CreateJobObject = system("CreateJobObjectW", HANDLE, wintypes.LPVOID, wintypes.LPCWSTR)
    AssignProcessToJobObject = system("AssignProcessToJobObject", BOOL, HANDLE, HANDLE)
    QueryInformationJobObject = system(
        "QueryInformationJobObject", BOOL, HANDLE, ctypes.c_int, wintypes.LPVOID, DWORD, wintypes.LPVOID
    )
    TerminateJobObject = system("TerminateJobObject", BOOL, HANDLE, wintypes.UINT)
    CreateToolhelp32Snapshot = system("CreateToolhelp32Snapshot", HANDLE, DWORD, DWORD)
    Thread32First = system("Thread32First", BOOL, HANDLE, wintypes.LPVOID)
    Thread32Next = system("Thread32Next", BOOL, HANDLE, wintypes.LPVOID)
    OpenProcess = system("OpenProcess", HANDLE, DWORD, BOOL, DWORD)
    OpenThread = system("OpenThread", HANDLE, DWORD, BOOL, DWORD)
    ResumeThread = system("ResumeThread", DWORD, HANDLE)
    CloseHandle = system("CloseHandle", BOOL, HANDLE)

    def checked(result):
        if result in (None, 0, 0xFFFFFFFF, wintypes.HANDLE(-1).value):
            raise ctypes.WinError(ctypes.get_last_error())
        return result


# Windows opens no socket without this one. It names the folder of Windows and nothing of the user.
ENVIRONMENT = {name: value for name, value in os.environ.items() if name == "SYSTEMROOT"}
FRAME = 1024
MAX_ITEM = 64 * 1024
FIELDS = {"protocol", "release", "version", "operation", "route", "identity", "evidence", "target"}


def unique(pairs):
    result = dict(pairs)
    if len(pairs) != len(result):
        raise ValueError("duplicate field")
    return result


def line(raw):
    if len(raw) > FRAME or raw.count(b"\n") != 1 or not raw.endswith(b"\n"):
        raise ValueError("bad frame")
    record = json.loads(raw.decode("utf-8"), object_pairs_hook=unique)
    if not isinstance(record, dict) or type(record.get("v")) is not int or record["v"] != 1:
        raise ValueError("unsupported envelope")
    return record


def package_id(manifest, script):
    return sha256(manifest + b"\0" + script).hexdigest()


@dataclass(frozen=True)
class Installation:
    # The owner supplies this directory and digest out of band, never through a peer or link.
    folder: Path
    pin: str

    def read(self):
        with (self.folder / "manifest.json").open("rb") as manifest, (self.folder / "helper.py").open("rb") as program:
            raw = manifest.read(FRAME + 1)
            source = program.read(MAX_ITEM + 1)
        if not source or len(source) > MAX_ITEM or self.pin != package_id(raw, source):
            raise ValueError("package changed")
        info = line(raw)
        if set(info) != FIELDS | {"v"} or info["operation"] not in ("upload", "fetch"):
            raise ValueError("unsupported manifest")
        for key in FIELDS:
            if not isinstance(info[key], str) or not re.fullmatch("[a-z0-9][a-z0-9._-]{0,62}", info[key]):
                raise ValueError("invalid descriptor")
        return info, source


def catalog(approved):
    """Read only local approvals. Listing never starts a helper."""
    result = {}
    for package in approved:
        try:
            result[package.pin] = package.read()[0]
        except (OSError, ValueError, RecursionError):
            continue
    return result


@dataclass(frozen=True)
class Item:
    size: int
    digest: str
    source: bytes | None = None

    def matches(self, data):
        return len(data) == self.size and sha256(data).hexdigest() == self.digest


def pump(key, stream, limit, arrived):
    """Read one pipe in a thread until it ends or has one byte too many.

    The thread owns its descriptor, so the host can close the stream at any time."""
    own = os.dup(stream.fileno())

    def read():
        left = limit + 1
        try:
            while left and (data := os.read(own, min(8192, left))):
                arrived.put((key, data))
                left -= len(data)
        finally:
            os.close(own)
            arrived.put((key, b""))

    Thread(target=read, daemon=True).start()


def snapshot(path):
    """Open a file to read. Its name goes at once, or on Windows with the last handle."""
    if sys.platform == "win32":
        return os.fdopen(os.open(path, os.O_RDONLY | os.O_BINARY | os.O_TEMPORARY), "rb")
    stream = path.open("rb")
    path.unlink()
    return stream


def named(handle):
    """How the helper finds its end of an item."""
    if sys.platform == "win32":
        return {"handle": msvcrt.get_osfhandle(handle.fileno())}
    return {"fd": handle.fileno()}


def inherit(streams):
    """Pass these items to the helper, and no other handle."""
    if sys.platform != "win32":
        return {"pass_fds": tuple(item["fd"] for item in streams), "start_new_session": True}
    given = [item["handle"] for item in streams]
    for handle in given:
        os.set_handle_inheritable(handle, True)
    # It starts suspended, so that it cannot start a program before `confined` holds it.
    return {
        "startupinfo": subprocess.STARTUPINFO(lpAttributeList={"handle_list": given}),
        "creationflags": CREATE_SUSPENDED,
    }


@contextmanager
def closing(handle):
    try:
        yield checked(handle)
    finally:
        CloseHandle(handle)


def resume(pid, before_resume):
    """Let a suspended process run. Popen keeps no handle of its first thread, so look for it."""
    with closing(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)) as threads:
        entry = ThreadEntry(size=ctypes.sizeof(ThreadEntry))
        found = Thread32First(threads, ctypes.byref(entry))
        while found:
            if entry.process == pid:
                with closing(OpenThread(THREAD_SUSPEND_RESUME, False, entry.thread)) as thread:
                    before_resume()
                    checked(ResumeThread(thread))
                return
            found = Thread32Next(threads, ctypes.byref(entry))
    raise OSError("the helper has no thread")


@contextmanager
def confined(child, before_resume=lambda: None):
    """End the helper and the programs that it started when the block ends."""
    if sys.platform != "win32":
        try:
            yield
        finally:
            # Also when the helper is gone: its programs keep the group, and so its number.
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        return
    # A job also holds the programs whose parent has gone.
    try:
        with closing(CreateJobObject(None, None)) as job:
            with closing(OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, False, child.pid)) as process:
                checked(AssignProcessToJobObject(job, process))
            try:
                resume(child.pid, before_resume)
                yield
            finally:
                TerminateJobObject(job, 1)
                # Wait until they ended.
                counts = JobCounts()
                deadline = monotonic() + 2
                while monotonic() < deadline:
                    size = ctypes.sizeof(counts)
                    checked(QueryInformationJobObject(job, JOB_COUNTS, ctypes.byref(counts), size, None))
                    if not counts.active:
                        break
                    sleep(0.005)
    finally:
        child.kill()


@contextmanager
def workspace():
    """A folder that goes when the block ends. Windows holds the files of an ended program a moment longer."""
    folder = TemporaryDirectory()
    try:
        yield folder.name
    finally:
        deadline = monotonic() + 2
        while True:
            try:
                folder.cleanup()
                break
            except PermissionError:
                if monotonic() >= deadline:
                    raise
                sleep(0.005)


def consume(child, outputs, deadline, stopped):
    """Drain a bounded reply and at most two write-only item pipes concurrently."""
    if not child.stdout:
        raise ValueError("missing reply pipe")

    def wait_slice():
        left = deadline - monotonic()
        if left <= 0 or stopped():
            raise TimeoutError
        return min(left, 0.05)

    buffers: dict[int | str, bytearray] = {}
    limits = {}
    arrived = Queue()
    for key, stream, limit in [("reply", child.stdout, FRAME), *outputs]:
        buffers[key], limits[key] = bytearray(), limit
        pump(key, stream, limit, arrived)
    reading = len(buffers)
    while reading:
        try:
            key, data = arrived.get(timeout=wait_slice())
        except Empty:
            continue
        reading -= not data
        buffers[key].extend(data)
        if len(buffers[key]) > limits[key]:
            raise ValueError("too many bytes")
    # A helper can close every pipe and keep running. Until its clean exit
    # we still need to honour cancellation and the original deadline.
    while True:
        try:
            code = child.wait(timeout=wait_slice())
            break
        except subprocess.TimeoutExpired:
            continue
    if code != 0 or stopped() or monotonic() >= deadline:
        raise ValueError("helper failed")
    return line(bytes(buffers.pop("reply"))), buffers


class CancelledBeforeStart(Exception):
    """No helper code has run, even if Windows already holds a suspended process."""


def check_start(deadline, stopped):
    if stopped() or monotonic() >= deadline:
        raise CancelledBeforeStart


def exchange(source, operation, items, deadline, stopped):
    with workspace() as work, ExitStack() as stack:
        # Execute the verified snapshot. A replacement needs a new approval.
        script = Path(work) / "helper.py"
        script.write_bytes(source)
        streams, outputs, handles = [], [], []
        for slot, item in enumerate(items):
            if operation == "upload":
                path = Path(work) / str(slot)
                path.write_bytes(item.source)
                handle = stack.enter_context(snapshot(path))
            else:
                reader, writer = os.pipe()
                stream = stack.enter_context(os.fdopen(reader, "rb"))
                handle = stack.enter_context(os.fdopen(writer, "wb"))
                outputs.append((slot, stream, item.size))
            # A launcher may have closed any of stdin, stdout or stderr. Popen
            # redirects all three, so keep every item outside those numbers.
            while handle.fileno() < 3:
                handles.append(handle)
                handle = stack.enter_context(os.fdopen(os.dup(handle.fileno()), handle.mode))
            streams.append({"slot": slot, **named(handle), "size": item.size})
            handles.append(handle)
        request = json.dumps({"v": 1, "op": operation, "items": streams}).encode() + b"\n"
        inheritance = inherit(streams)
        check_start(deadline, stopped)
        with subprocess.Popen(
            [sys.executable, "-I", "-B", script],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            cwd=work,
            env=ENVIRONMENT,
            **inheritance,
        ) as child:
            with confined(child, before_resume=lambda: check_start(deadline, stopped)):
                for handle in handles:
                    handle.close()
                if child.stdin is None:
                    raise ValueError("missing request pipe")
                child.stdin.write(request)
                child.stdin.close()
                return consume(child, outputs, deadline, stopped)


def transfer(approved, selection, requirements, items, *, consent, stopped=lambda: False, timeout=5):
    """Return local evidence and checked bytes. Only the caller can commit a destination."""
    deadline = monotonic() + timeout
    package = next((p for p in approved if p.pin == selection), None)
    if not package:
        return "unavailable", ()
    try:
        info, source = package.read()
    except (OSError, ValueError, RecursionError):
        return "unavailable", ()
    required = {key: info[key] for key in ("operation", "target", "route", "identity", "evidence")}
    if requirements != required or info["evidence"] == "saved":
        return "unsupported", ()
    if consent is not True:
        return "declined", ()
    upload = info["operation"] == "upload"
    if not (1 <= len(items) <= (1 if upload else 2)):
        return "unsupported", ()
    for item in items:
        if not 0 <= item.size <= MAX_ITEM or (item.source is not None) != upload:
            return "unsupported", ()
        if item.source is not None and not item.matches(item.source):
            return "changed", ()
    try:
        check_start(deadline, stopped)
        reply, data = exchange(source, info["operation"], items, deadline, stopped)
        if set(reply) == {"v", "state"}:
            state = reply["state"]
            if state in ("cancelled", "declined") and not any(data.values()):
                return state, ()
            if upload and state == "acknowledged":
                return "acknowledged", ()
            if not upload and state == "received" and all(item.matches(data[i]) for i, item in enumerate(items)):
                return "received", tuple(bytes(data[i]) for i in range(len(items)))
    except CancelledBeforeStart:
        return "cancelled", ()
    except (OSError, ValueError, RecursionError, subprocess.TimeoutExpired):
        pass
    # A late cancellation, a crash or an empty reply cannot prove the remote stopped.
    return "unconfirmed", ()
