"""The iroh binding, the sender's and receiver's side of a transfer, and what is kept on disk."""

import asyncio
import atexit
import ctypes
import errno
import json
import os
import queue
import secrets
import shutil
import stat
import sys
import threading
import time
import traceback
import warnings
import weakref
from collections import Counter
from contextlib import contextmanager, suppress
from dataclasses import dataclass
from pathlib import Path
from typing import Callable

from blake3 import blake3
from iroh import iroh_ffi as iroh

from . import rules
from .rules import Declined, ItemFailed, Lost, Malformed
from .v2 import frames as v2
from .v2 import route
from .v2 import code as locks
from .v2.code import Codes, Turn, lock_of, patient
from .v2.holding import Holding
from .v2.places import Places
from .v2.room import RELAYED, Answer, Placements, address_in
from .v2.session import race
from .v2.trust import Trust
from .v2 import receive as receive_v2
from .v2 import pickup as pickup_v2
from .v2.pause import Stop, Stops
from .v2.route import enforced, reached

FINAL = {"saved", "received"}
CAPS = ["text", "resume", "fetch", "token", "delivery"]
ABOUT = {"app": "peerdrop-py/0.1", "device_name": "peerdrop-py", "device_kind": "cli"}
FIRST_MESSAGE = 30  # seconds
ANSWER = 300
KEPT_USES = 64  # uses of a token kept by name; a retry of one is free
LINGER = 15
LOCAL_PATH = 6  # seconds a peer without a token has to show that it is on this network
NO_PATH = 15  # and in all, over v2, when iroh lists no path of its connection by then (v2 §9.1)
KEPT_PARTIALS, KEPT_DAYS = 32, 7
# How long a part of unknown length stays after its last byte. Nobody can go on with it, but another
# process may still be writing it.
KEPT_PIPE = 3600
STEP = 16 * 1024 * 1024
HOLD = 5  # seconds the end of a program waits for iroh, in all


def _fast_write(self, value):
    """iroh 1.2.0's generated code copies bytes one at a time in Python, about 2 MB/s."""
    with self._reserve(len(value)):
        start = ctypes.addressof(self.rbuf.data.contents) + self.rbuf.len
        ctypes.memmove(start, bytes(value), len(value))


iroh._UniffiRustBufferBuilder.write = _fast_write

_to_free = queue.SimpleQueue()


def _free_here():
    while True:
        free, held = _to_free.get()
        try:
            free(held)
        except Exception:  # as in any __del__: say so, and go on with the next one
            traceback.print_exc()
        del free, held  # or the last one stays until the next comes


def _freed_later(free):
    """iroh 2.0.0 calls Python from its own threads, at times with its lock on the connection held.
    Python may collect garbage there, and to free a stream takes the same lock: that thread then
    waits for itself, and the program stops with it (#441). A thread of Python can stop too: it may
    collect while it holds the lock of iroh's handle map, which that call from iroh waits for.
    So a thread that holds neither lock frees them all."""

    def __del__(self):
        _to_free.put((free, self))

    return __del__


for _kind in list(vars(iroh).values()):
    if isinstance(_kind, type) and "__del__" in vars(_kind):
        _kind.__del__ = _freed_later(_kind.__del__)
threading.Thread(target=_free_here, name="iroh-free", daemon=True).start()


def _called_by_iroh(frame):
    while frame.f_back:
        frame = frame.f_back
    return frame.f_code.co_filename == iroh.__file__


def _hold_iroh():
    """Python before 3.13.8 ends a thread that calls it at its end. For a thread of iroh that aborts
    the whole program (#447). iroh 2.0.0 runs its tasks on one thread, so a call from there that
    does not come back stops them all. It only sleeps: what Python frees at its end cannot wake it.
    An atexit handler from before the import of this module runs after this: it must not wait for iroh."""
    if iroh._UniffiContinuationHandleMap._counter == iroh._UNIFFI_HANDLEMAP_INITIAL:
        return  # iroh never ran
    here, called = threading.get_ident(), queue.SimpleQueue()
    end = time.monotonic() + HOLD

    def left():
        if (seconds := end - time.monotonic()) <= 0:
            raise TimeoutError("iroh is not held")
        return seconds

    def stay(_=None):
        called.put(None)
        time.sleep(1e9)

    @iroh._UNIFFI_RUST_FUTURE_CONTINUATION_CALLBACK
    def hold(_number, code):
        if threading.get_ident() == here:
            called.put(code)
        else:
            stay()

    async def bound():
        async with asyncio.timeout(left()):
            return await iroh.Endpoint.bind(
                iroh.EndpointOptions(
                    preset=iroh.preset_minimal(), relay_mode=iroh.RelayMode.disabled(), bind_addr="127.0.0.1:0"
                )
            )

    def answer(ask, *of):
        """What a thread says to that. One that stays gets the time to fall asleep first."""
        usual = sys.getswitchinterval()
        sys.setswitchinterval(0.5)  # until then only a thread that waits lets another one run
        try:
            ask(*of)
            return called.get(timeout=left())
        finally:
            sys.setswitchinterval(usual)

    ctypes.pythonapi.Py_IncRef(ctypes.py_object(hold))  # the thread stays inside it
    try:
        answer(_to_free.put, (stay, None))  # to free is to call iroh, which may call Python
        while True:  # the close may be done at once, many times in a row, and then holds nothing (#605)
            closing = iroh._UniffiLib.uniffi_iroh_ffi_fn_method_endpoint_close(
                asyncio.run(bound())._uniffi_clone_handle()
            )
            code = iroh._UNIFFI_RUST_FUTURE_POLL_WAKE
            while code == iroh._UNIFFI_RUST_FUTURE_POLL_WAKE:
                code = answer(iroh._UniffiLib.ffi_iroh_ffi_rust_future_poll_void, closing, hold, 0)
            if code is None:
                break
        time.sleep(0.001)
        while any(map(_called_by_iroh, sys._current_frames().values())):  # a helper thread on its way out
            left()
            time.sleep(0.001)
    except Exception:  # without the hold the program ends as it did before: say so
        traceback.print_exc()


if sys.version_info < (3, 13, 8) and sys.platform != "win32":
    atexit.register(_hold_iroh)


class _CallbackLoop:
    """iroh 2.0.0 drops a path callback from a Rust thread via call_soon.
    Use the thread-safe entry point on that fallback only. The running loop stays unchanged.
    """

    def __init__(self, loop):
        self._loop = loop
        self.call_soon = loop.call_soon_threadsafe

    def __getattr__(self, name):
        return getattr(self._loop, name)


class PathWatch(iroh.PathEventCallback):
    """Calls `found` for each local path, also one that is closed again at once."""

    def __init__(self, found):
        self.found = found

    async def on_event(self, event):
        address = getattr(event, "remote_addr", None)  # none when some events were missed
        if address and route.kind(address, "://" not in address) == "lan_direct":
            self.found()


class AskPerson(Exception):
    """Going on could make a second copy, so a person decides (§3.7)."""


def short_hash(*parts) -> str:
    return blake3(json.dumps(parts).encode()).hexdigest()[:32]


def hash_start(file: Path, length: int, hashed=lambda n: None):
    """A hasher that has read the first `length` bytes. `hashed` hears how many so far."""
    hasher, total = blake3(), length
    with open(file, "rb") as f:
        while length and (data := f.read(min(length, 1 << 20))):
            hasher.update(data)
            length -= len(data)
            hashed(total - length)
    return hasher


def modified_ms(stat) -> int | None:
    ms = stat.st_mtime_ns // 1_000_000
    return ms if 0 <= ms <= rules.MAX_INT else None


async def _denied(request) -> Answer:
    return Answer("denied")


def free_space(folder) -> int:
    try:
        return shutil.disk_usage(folder).free
    except OSError:  # not a reason to decline (§3.6)
        return 2**64


def on_disk(file: Path) -> int:
    """How many bytes of a partial file are on the disk. Holes are none (v2 §9.2)."""
    stat = file.stat()
    if os.name != "nt":
        return min(stat.st_size, stat.st_blocks * 512)
    size = ctypes.windll.kernel32.GetCompressedFileSizeW
    size.restype, high = ctypes.c_ulong, ctypes.c_ulong()
    low = size(str(file), ctypes.byref(high))
    if low == 2**32 - 1:  # the system cannot tell
        return 0
    return min(stat.st_size, high.value << 32 | low)


def collect(paths, text=None, most=rules.MAX_ITEMS, keep=(), left_out=None) -> tuple[list[dict], dict[str, Path]]:
    """The items to offer, and the file behind each id. Ids follow the order of the paths.

    `keep` holds the experiments of §11.4 that a person chose: with "x-symlink" a link inside a
    folder goes as a link if its target passes the receiver's rules, and with "x-exec-mode" a file
    that may run says so. Other links, and FIFOs, sockets and devices, are never offered nor read:
    they go to `left_out`, if given, to be shown to the person. A link is never followed inside a
    folder, so one that loops cannot hold the walk."""
    found, links, left_out = [], {}, [] if left_out is None else left_out
    roots = list(dict.fromkeys(Path(path).resolve(strict=True) for path in paths))
    for path, root in zip(roots, rules.distinct([(path.name, str(path)) for path in roots])):
        if path.is_file():
            found.append((root, path))
        elif not path.is_dir():
            left_out.append(path)
        for folder, dirs, files in os.walk(path):
            rel = (Path(root) / Path(folder).relative_to(path)).as_posix()
            # Links to folders: os.walk lists them but does not go in.
            linked = [name for name in dirs if is_link(Path(folder) / name)]
            dirs[:] = sorted(name for name in dirs if name not in linked)
            # Kept as an empty folder if nothing in it goes, as Rust keeps it.
            empty, at = not dirs, len(found)
            for name in sorted(files + linked):
                file = Path(folder) / name
                if is_link(file):
                    target = os.readlink(file) if "x-symlink" in keep else None
                    if target and rules.link_target(f"{rel}/{name}", target, 1024):
                        links[f"{rel}/{name}"] = target
                        found.append((f"{rel}/{name}", None))
                    else:
                        left_out.append(file)
                elif regular(file):
                    found.append((f"{rel}/{name}", file))
                else:
                    left_out.append(file)
            if empty and len(found) == at:
                found.append((rel, None))
    items, sources = [], {}
    for number, (name, file) in enumerate(found, 1):
        try:
            name.encode()
        except UnicodeEncodeError:  # the system gave bytes that are no text
            raise ValueError(f"this name is not Unicode: {name!r}") from None
        if not rules.path_ok(name, windows=False):
            raise ValueError(f"PeerDrop cannot carry this name: {name!r}")
        item = {"id": str(number), "kind": "file" if file else "dir", "path": name}
        if name in links:
            item |= {"kind": "x-symlink", "x-target": links[name]}
        if file:
            got = file.stat()
            item["size"] = got.st_size
            if (ms := modified_ms(got)) is not None:
                item["modified_ms"] = ms
            if "x-exec-mode" in keep and got.st_mode & 0o111:
                item["x-exec"] = True
            sources[item["id"]] = file
        items.append(item)
    if text is not None:
        items.append({"id": "text", "kind": "text", "text": text})
    if not 1 <= len(items) <= most:
        raise ValueError(f"a delivery holds 1 to {most:,} items")
    return items, sources


def regular(file: Path) -> bool:
    """Neither a FIFO, a socket nor a device. One that is gone since the walk saw it fails when it
    is opened, as any file that goes away."""
    try:
        return stat.S_ISREG(file.lstat().st_mode)
    except FileNotFoundError:
        return True


def still_there(file: Path):
    """Raises if a folder on the way to a chosen file was swapped for a link.

    shortcut: checked after opening, by path, so a swap that is undone in between is missed; the
    Rust crate holds the folder open and goes by handle. Enough for a test peer.
    """
    if Path(os.path.realpath(file)) != file:
        raise OSError("a folder became a link")


def is_link(path) -> bool:
    return os.path.islink(path) or os.path.isjunction(path)


def folder_below(root: Path, parts) -> Path:
    """Makes the folders `parts` names, and passes no link. Where something else has a name, the
    folder gets a number: a failure would tell the sender that it is there.

    shortcut: checks by path just before use; as in `still_there`.
    """
    at = root
    for part in parts:
        for n in range(1, 100):
            new = at / rules.numbered(part, n)
            with suppress(FileExistsError):
                new.mkdir()
            if new.is_dir() and not is_link(new):
                at = new
                break
        else:
            raise OSError("no name for a folder")
    return at


def folder_held(root: Path, parts) -> int:
    """`folder_below` by handle: opens each folder from the one before it, never through a link, and
    returns the last one open. Unix only, as links are (§11.4)."""
    at = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
    try:
        for part in parts:
            for n in range(1, 100):
                name = rules.numbered(part, n)
                with suppress(FileExistsError):
                    os.mkdir(name, dir_fd=at)
                try:
                    inner = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=at)
                except OSError as e:
                    if e.errno in (errno.ELOOP, errno.ENOTDIR):
                        continue  # a link or a file has this name
                    raise
                os.close(at)
                at = inner
                break
            else:
                raise OSError("no name for a folder")
        return at
    except BaseException:
        os.close(at)
        raise


def partials_in(root: Path) -> Path:
    """The place of unfinished files, which no link may lead away."""
    folder = root / rules.PARTIALS
    folder.mkdir(exist_ok=True)
    if is_link(folder):
        raise OSError("the place of unfinished files is a link")
    return folder


def remove_partials(*partials: Path):
    """Leaves nothing of them that a later attempt could go on from."""
    for partial in partials:
        try:
            partial.unlink(missing_ok=True)
        except OSError:  # Windows removes none that is open
            with suppress(OSError):
                os.truncate(partial, 0)


async def to_disk(sync, *partials: Path):
    """Runs `sync` in a thread. If the disk refuses, the partials go: it may say yes the second time,
    with those bytes gone. A cancel waits for the answer, or nobody would hear of a refusal."""
    # No task, as `asyncio.run` cancels each of those when the program ends.
    work, cancelled = asyncio.get_running_loop().run_in_executor(None, sync), None
    while not work.done():
        try:
            await asyncio.wait({work})
        except asyncio.CancelledError as e:
            cancelled = e
    if work.exception():
        remove_partials(*partials)
    if cancelled:
        raise cancelled
    work.result()


def mark(file: Path) -> bool:
    """Marks a file from somebody else, before it has its name (v2 §9.2.1). False if the disk has
    no place for the mark; any other failure keeps the file from its final name."""
    if sys.platform == "darwin":
        fsetxattr = ctypes.CDLL(None, use_errno=True).fsetxattr
        fsetxattr.argtypes = [
            ctypes.c_int,
            ctypes.c_char_p,
            ctypes.c_char_p,
            ctypes.c_size_t,
            ctypes.c_uint32,
            ctypes.c_int,
        ]
        fsetxattr.restype = ctypes.c_int
        fd = os.open(file, os.O_WRONLY | os.O_NOFOLLOW)
        try:
            marked = quarantine(fd, fsetxattr)
            os.fsync(fd)
        finally:
            os.close(fd)
        return marked
    if os.name != "nt":
        return True
    try:
        with open(f"{file}:Zone.Identifier", "wb") as stream:
            stream.write(b"[ZoneTransfer]\r\nZoneId=3\r\n")
            stream.flush()
            os.fsync(stream.fileno())
    except OSError:
        import msvcrt

        flags = ctypes.c_ulong()
        with file.open("rb") as source:
            handle = ctypes.c_void_p(msvcrt.get_osfhandle(source.fileno()))
            volume = ctypes.windll.kernel32.GetVolumeInformationByHandleW
            known = volume(handle, None, 0, None, None, ctypes.byref(flags), None, 0)
        if not known or flags.value & 0x40000:  # FILE_NAMED_STREAMS
            raise
        return False
    return True


def quarantine(fd: int, fsetxattr) -> bool:
    """Writes `com.apple.quarantine` on an open file, for `mark`."""
    value = f"0081;{int(time.time()):08x};PeerDrop;".encode()
    if fsetxattr(fd, b"com.apple.quarantine", value, len(value), 0, 0) == 0:
        return True
    code = ctypes.get_errno()
    if code != errno.ENOTSUP:  # the documented macOS result for a disk without extended attributes
        raise OSError(code, os.strerror(code))
    return False


def named(items: list[dict], results: dict) -> list[dict]:
    """Results for the person here, with the paths that no message may hold."""
    paths = {i["id"]: {"path": i["path"]} if "path" in i else {} for i in items}
    return [results[i["id"]] | paths[i["id"]] for i in items if i["id"] in results]


def holds(path: str, digest: str) -> bool:
    """Whether the file is there, whole. A pipe would keep a reader waiting."""
    file = Path(path)
    try:
        if not file.is_file() or is_link(file):
            return False
        return hash_start(file, file.stat().st_size).hexdigest() == digest
    except OSError:
        return False


def private(path, flags):
    """An `opener`: only the owner reads what it makes, also in a folder that others can enter."""
    return os.open(path, flags, 0o600)


def _modified(file: Path, now: float) -> tuple[bool, float]:
    """A future time predates a clock reset. Allow two seconds for file time rounding."""
    at = file.stat().st_mtime
    return at <= now + 2, at


class Store:
    """One append-only file of JSON lines per record: a crash loses at most the last line."""

    def __init__(self, home: Path):
        self.home = home
        # Also on Windows this keeps other users out, with all that is made in it.
        home.mkdir(0o700, parents=True, exist_ok=True)
        # Held around each step that changes a token's file, by every process on this home.
        self.lock = lock_of(home)
        Turn.clear(home / "turns")

    def file(self, kind, key) -> Path:
        return self.home / kind / f"{short_hash(key)}.jsonl"

    def turn(self, file: Path) -> Turn:
        # A share and an incoming delivery can have the same peer and id.
        prefix = "" if file.parent.name == "deliveries" else f"{file.parent.name}-"
        return Turn(self.home / "turns" / f"{prefix}{file.stem}.lock")

    def append(self, kind, key, value):
        file = self.file(kind, key)
        file.parent.mkdir(exist_ok=True)
        with open(file, "a", encoding="utf-8", opener=private) as f:
            f.write("\n" + json.dumps(value))

    def begin(self, kind, key, value):
        """`append` for the first line. FileExistsError if there is a file, also for one of two processes
        at once: this needs no lock."""
        file = self.file(kind, key)
        file.parent.mkdir(exist_ok=True)
        open(file, "x", opener=private).close()
        self.append(kind, key, value)  # at the end, so that it never covers a line of another process

    def read(self, kind, key) -> list:
        return self._look(kind, lambda: self._lines(self.file(kind, key)))

    def _look(self, kind, read):
        """Looks at what is there now, also while another program keeps the lock, as `Trust` does. Whoever
        writes after it holds the lock around all of it."""
        if kind != "tokens":
            return read()
        # Windows deletes and replaces no file that somebody reads, so take turns with a writer if possible.
        if locks.OPEN_FILES_STAY and (self.home / kind).is_dir():
            with suppress(BlockingIOError, PermissionError), self.lock.where_supported():
                return read()
        return patient(read)

    def rewrite(self, kind, key, values):
        """Replaces the record whole: a crash leaves the old one or the new one."""
        file = self.file(kind, key)
        part = file.with_suffix(".part")
        with open(part, "w", encoding="utf-8", opener=private) as f:
            f.write("".join("\n" + json.dumps(v) for v in values))
        patient(lambda: os.replace(part, file))

    def remove(self, kind, key):
        self.file(kind, key).unlink(missing_ok=True)

    def all(self, kind) -> list[list]:
        return self._look(kind, lambda: [self._lines(f) for f in (self.home / kind).glob("*.jsonl")])

    def prune(self, kind, keep: int, spared=frozenset()):
        now = time.time()
        files = {}
        for file in (self.home / kind).glob("*.jsonl"):
            if file not in spared:
                with suppress(FileNotFoundError):
                    files[file] = _modified(file, now)
        for file in sorted(files, key=files.__getitem__, reverse=True)[keep:]:
            # A retry may have started or finished since we listed the records.
            with self.turn(file).if_free() as free, suppress(FileNotFoundError):
                if free and _modified(file, now) == files[file]:
                    file.unlink()

    @staticmethod
    def _lines(file) -> list:
        out = []
        with suppress(FileNotFoundError):
            for line in file.read_text("utf-8").split("\n"):
                with suppress(ValueError):
                    out.append(json.loads(line))
        return out

    def secret_key(self) -> bytes:
        file = self.home / "key"
        if not file.exists():
            flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0)
            with os.fdopen(os.open(file, flags, 0o600), "wb") as f:
                f.write(secrets.token_bytes(32))
        return file.read_bytes()


class Control:
    """The control stream."""

    def __init__(self, bi):
        self._send, self._recv, self._next = bi.send(), bi.recv(), None

    async def send(self, message: dict):
        try:
            await self._send.write_all(rules.encode(message))
        except iroh.IrohError as e:
            raise Lost from e

    async def arrival(self, timeout=None):
        """Waits for the next message, or for the end, and leaves it for `receive`."""
        if not self._next:
            self._next = asyncio.ensure_future(rules.read_message(self._recv.read))
            self._next.add_done_callback(lambda t: t.cancelled() or t.exception())
        done, _ = await asyncio.wait({self._next}, timeout=timeout)
        if not done:
            raise Lost

    async def receive(self, timeout=None) -> dict:
        await self.arrival(timeout)
        assert self._next  # `arrival` made it
        try:
            message = self._next.result()
        except iroh.IrohError as e:
            raise Lost from e
        self._next = None
        return message


@dataclass
class Incoming:
    """What a receiver keeps while the files of one transfer arrive."""

    transfer: str
    root: Path
    files: dict  # id -> item, for each accepted file
    partials: dict  # id -> its temporary file
    starts: dict  # id -> (offset, hasher) of a part that goes on
    names: dict  # id -> final path
    held: dict  # id -> the room that is promised to it and not yet written (§3.6)
    spare: float  # bytes of unknown size that the receiver's own limit still allows
    settle: Callable
    delivery: list  # the key of its record
    token: str | None = None  # whose byte budget counts an item of unknown length
    place: Path | None = None  # where `root` is, if that only leads to an open folder


@dataclass
class Ways:
    """What lets a transfer go on: a token of this side, and the pairing with the other peer. It
    stops when either ends (§3.4, v2 §11.3), and when the person cancels everything."""

    peer: "Peer"
    token: str | None  # its id
    paired: dict | None

    def ended(self) -> str | None:
        """The reason, once one of them ended."""
        if not self.peer.trust.stands(self.paired):
            return "unauthorized"
        if self.token and not self.peer.store.read("tokens", self.token):
            return "token_invalid"
        return None

    def over(self) -> bool:
        return self.peer.cancelled.is_set() or bool(self.ended())

    async def wait(self):
        """Returns once this is over. An unpairing takes it a second to see, so ask `over` as well
        where an answer comes in."""
        revoked = self.peer._stop(self.token).wait()
        await race(stopped=self.peer.stopped(self.paired), revoked=revoked)


async def say_cancel(control, transfer):
    await control.send({"type": "cancel", "transfer_id": transfer, "reason": "user_cancelled"})


PEERS = weakref.WeakSet()  # of this process


class Peer:
    def __init__(self, endpoint, store: Store, report=lambda event: None):
        self.endpoint, self.store, self.report = endpoint, store, report
        self.id = endpoint.id().to_bytes().hex()
        self.route_policy = "auto"  # over v2; `open` sets it, as it holds before the endpoint
        self.throwaway = None  # the key, if this peer has one for a single meeting
        self._checked_relays: set[str] = set()
        self._checking_relays = asyncio.Lock()
        self.inbox = None  # a folder for offers without a token; setting it makes the peer visible
        # async (offer) -> the person's answer, needed for such offers: a bool, or over v2 also
        # the ids of the items to take
        self.ask = None
        self.shared = None  # over v2: a file or a folder that a peer may fetch without a token
        # Whether only peers that know a code of `codes` may offer without a token (v2 §11.2). An
        # experiment without an outside review of its cryptography: only a person turns it on.
        self.short_code = False
        # Whether files that shrink go packed with zstd over v2, to a peer that wants that too
        # (v2 §11.6). An experiment: only a person turns it on.
        self.compress = False
        # Whether small files travel together on mode 2 batch streams over v2 (v2 §11.9). An
        # experiment: off unless a person turns it on.
        self.small_batch = False
        self.codes = Codes(store.home)
        self.trust = Trust(store.home)  # who is paired (v2 §11.3)
        self.contacts_only = False  # whether only they may offer without a token
        # Whether the receive grants in `trust.grants` are looked at, over v2. An experiment that nobody
        # has reviewed: only a person turns it on.
        self.receive_grants = False
        # Whether peers may pair with this one now: None, "code" with a code of `codes`, or "qr"
        # with the link that it shows. As much of an experiment.
        self.pairing = None
        # Whether a peer that fetches may see previews of the pictures it is offered (v2 §11.5). An
        # experiment: only a person turns it on.
        self.previews = False
        # Whether this peer gives and takes permissions to use a holder (v2 §11.11). An experiment:
        # only a person turns it on.
        self.holding = False
        self.holds = Holding(store.home)
        # As a holder: `room.open` turns it on. async (room.Request) -> room.Answer, asked after every
        # check, and `hold_free`, the bytes free where it would hold files, or None if unknown: no room.
        self.room = self.trust.room
        self.hold = _denied
        self.hold_free = lambda: None
        self.placements = Placements(store.home)  # as a sender, what it asked of holders
        # As the recipient, whether to take a file from a holder: async (pickup.Held) -> "yes", which
        # saves it in `inbox`, "no", which its sender hears for good, or "later". None says "later".
        self.held = None
        self.pickups = pickup_v2.Pickups(self)
        # The experiments of §11.4 and §11.10 that a person turned on: "x-exec-mode", "x-symlink",
        # "x-text-intent". Both
        # sending and receiving; an offer with a token applies only those its token names.
        self.metadata = set()
        # async (request) -> None for a no, or what `Trust.pin` takes: `label`, and as `replace` the
        # id of the device in `key_changed`, if the person checked that this one takes its place
        self.confirm = None
        self.about = ABOUT  # what paired peers see
        self.max_bytes = None  # the most that one transfer may bring
        self.attempts = 6
        self.free = free_space
        self.cancelled = asyncio.Event()
        self._stopping = weakref.WeakSet()  # the stops of each transfer that runs over v2
        self.serving = set()
        self._places = Places()
        self._place_of = weakref.WeakKeyDictionary()  # connection -> its key there
        self._stops = {}  # token id -> set when that token is revoked
        PEERS.add(self)
        self._room_held = {}  # transfer -> its drive, and `held` of `Incoming`
        self._nearby = {}  # peer -> when it was last on a local path
        self._local = weakref.WeakSet()  # the connections that had one, open or closed again
        self._uses_held = {}  # token id -> how many attempts rely on each reserved use
        self._bytes_held = {}
        self._manifests = asyncio.Semaphore(4)  # paged offers that may be read at once
        self._locks = weakref.WeakValueDictionary()

    @classmethod
    async def open(cls, home, listen=False, report=lambda event: None, route_policy="auto", throwaway=None):
        """`throwaway`: 32 random bytes as the key of this peer for one meeting (v2 §11.12), in place
        of the one in its home. The app keeps them in memory only, so that a retry can resume."""
        enforced(route_policy)
        peer = await cls._open(home, listen, report, throwaway)
        peer.route_policy = route_policy
        peer.throwaway = throwaway
        return peer

    @classmethod
    async def _open(cls, home, listen, report, throwaway):
        fallback = _CallbackLoop(asyncio.get_running_loop())
        iroh.uniffi_set_default_event_loop(fallback)  # ty: ignore[invalid-argument-type]
        store = Store(Path(home))
        port_file = store.home / "port"

        def options(port):
            # shortcut: direct addresses only, no relay; add one to reach peers behind a NAT
            return iroh.EndpointOptions(
                preset=iroh.preset_minimal(),
                relay_mode=iroh.RelayMode.disabled(),
                secret_key=throwaway or store.secret_key(),
                bind_addr=f"0.0.0.0:{port}",
                alpns=[v2.ALPN, rules.ALPN] if listen else [],
            )

        if not listen:
            return cls(await iroh.Endpoint.bind(options(0)), store, report)
        try:  # the old port, so that links keep working
            endpoint = await iroh.Endpoint.bind(options(int(port_file.read_text())))
        except (OSError, ValueError, iroh.IrohError):
            endpoint = await iroh.Endpoint.bind(options(0))
        port_file.write_text(endpoint.bound_sockets()[0].rpartition(":")[2])
        return cls(endpoint, store, report)

    def _lock(self, *key, kind="deliveries") -> Turn:
        """Held by the one attempt that may run for a delivery (§3.7)."""
        file = self.store.file(kind, key)
        return self._locks.setdefault(file, self.store.turn(file))

    def _runs(self, *key) -> bool:
        """Whether an attempt at a delivery runs, in any process."""
        lock = self._lock(*key)
        return lock.locked() or lock.taken()

    def cancel(self):
        """Cancels every transfer that runs. Finished files stay."""
        for stop in (self.cancelled, *self._stops.values()):
            stop.set()
        self._stop_items(Stop("cancel"))

    def cancel_items(self, ids):
        """Over v2: stops these items for good, and deletes what arrived of them."""
        if ids:
            self._stop_items(Stop("cancel", frozenset(ids)))

    def pause(self, ids=None, reason="user_paused"):
        """Over v2: stops these items, or all, and keeps what arrived. To go on, send them again
        with the same delivery id."""
        if ids is None or ids:
            self._stop_items(Stop("pause", None if ids is None else frozenset(ids), reason))

    def _stop_items(self, stop):
        for stops in self._stopping:
            stops.add(stop)

    def _wishes(self) -> Stops:
        """Hears what the person stops from now on."""
        return self.hears(Stops())

    def hears(self, stops: Stops) -> Stops:
        """Has `stops`, those of one transfer, hear too what the person stops of all."""
        self._stopping.add(stops)
        if self.cancelled.is_set():
            stops.add(Stop("cancel"))
        return stops

    async def stopped(self, paired=None):
        """Returns once everything is cancelled, or the peer of this record is unpaired."""
        await race(all=self.cancelled.wait(), unpaired=self.trust.unpaired(paired))

    async def _cancel_unpaired(self, paired, wishes: Stops):
        """Cancels the transfer that hears `wishes`, once the peer of this record is unpaired."""
        await self.trust.unpaired(paired)
        wishes.add(Stop("cancel"))

    async def _cancel_ungranted(self, grant, wishes: Stops):
        """Cancels the transfer that hears `wishes`, once its receive grant does not stand any more."""
        while not grant.gone():
            await asyncio.sleep(0.5)
        wishes.add(Stop("cancel"))

    async def open_to(self, peer: str, conn, within=None, unlisted=None) -> bool:
        """Whether a peer without a token, a code or a pairing may ask the person: only one on this
        network (v2 §9.1). `within`: how long `conn` may take to find a local path. `unlisted`: how
        long in all, if it has no path at all by then, so that nothing is known of it yet."""
        if self.short_code or self.contacts_only or self.trust.revoked(peer):
            return False
        # iroh may move the next connection of a peer to another path at once, and looks for a
        # local one only every 5 s: so a local path counts for 6 s.
        start = time.monotonic()
        if conn in self._local or start - self._nearby.get(peer, -LOCAL_PATH) < LOCAL_PATH:
            return True
        within = LOCAL_PATH if within is None else within
        near = await reached(conn, within, lambda path: path == "lan_direct" or conn in self._local)
        if not near and unlisted and not conn.paths():
            end = start + unlisted
            while (left := end - time.monotonic()) > 0 and conn.close_reason() is None:
                if conn in self._local or route.local_now(conn):
                    near = True
                    break
                await asyncio.sleep(min(0.1, left))
        if near:
            self._was_local(conn, peer)
        return near

    def _was_local(self, conn, peer: str):
        self._local.add(conn)
        self._nearby[peer] = time.monotonic()

    def _watch(self, conn, peer: str):
        """Notes when `conn` has a local path. It has to run from the start: iroh may keep another
        path, such as a VPN's, and close the local one within a millisecond (v2 §9.1).

        shortcut: a local path that closes before this runs is missed, and the peer is refused once.
        Watch from the handshake when iroh for Python can.
        """
        # One that is open now may close before the watch starts.
        if any(route.kind(path.remote_addr, path.is_ip) == "lan_direct" for path in conn.paths()):
            self._was_local(conn, peer)
        return conn.watch_path_events(PathWatch(lambda: self._was_local(conn, peer)))

    async def connected(self, session, first):
        """Runs a v2 session that can carry several transfers (v2 §4.2) to its end. An app that
        wants to start some over it gets hold of it here."""
        await session.run(first)

    def _stop(self, token) -> asyncio.Event:
        return self._stops.setdefault(token, asyncio.Event()) if token else self.cancelled

    # --- The issuer: tokens and incoming connections ---

    def issue(
        self,
        grant: str,
        target: Path,
        text=None,
        max_uses=None,
        expires_at=None,
        *,
        max_total_bytes=None,
        peer=None,
        first_peer=False,
        experiments=(),
    ):
        """A link with a token. One without limits stays the same over a restart."""
        if peer is not None and first_peer:
            raise ValueError("choose a named peer or the first peer")
        if max_total_bytes is not None and (type(max_total_bytes) is not int or max_total_bytes < 0):
            raise ValueError("the byte budget must be a nonnegative integer")
        token: dict = {"grant": grant, "target": str(Path(target).resolve()), "text": text,
                 "max_uses": max_uses, "expires_at": expires_at}  # fmt: skip
        if max_total_bytes is not None or peer is not None or first_peer:
            token.update(max_total_bytes=max_total_bytes, peer=peer, first_peer=first_peer)
        if experiments:  # §11.4: none unless named
            token["experiments"] = sorted(experiments)
        old = [t[0] for t in self.store.all("tokens") if t]
        same = [t for t in old if {**t, "token": None} == {**token, "token": None}]
        if same and max_uses is None and expires_at is None and "first_peer" not in token:
            token = same[0]
        else:
            token["token"] = rules.new_token()
            self.store.append("tokens", rules.token_id(rules.token_secret(token["token"])), token)
        addrs = self.endpoint.addr().direct_addresses()
        return rules.Link(self.id, grant, [], addrs, token["token"])

    def revoke(self, token: str):
        """Ends a token at once, with what runs on it. An OSError says that the token still works, for
        example because another program kept the lock of the store: what runs in this process ends all
        the same, but call it again."""
        try:
            with self.store.lock.where_supported():
                patient(lambda: self.store.file("tokens", token).unlink(missing_ok=True))
        finally:
            self._stop(token).set()

    async def serve(self):
        with suppress(OSError, ValueError):
            self.holds.forget()
        # Soon after the start: a person may move or change a file later.
        recovering = asyncio.create_task(self._recover())
        holding = asyncio.create_task(self.room.maintain())
        try:
            await self._accept()
        finally:
            recovering.cancel()
            holding.cancel()

    async def _accept(self):
        while incoming := await self.endpoint.accept_next():
            address = RELAYED
            with suppress(iroh.IrohError):
                came_from = await incoming.remote_addr()
                address = address_in(came_from.addr) if came_from.is_ip() else RELAYED
            task = asyncio.create_task(self._serve_one(incoming))
            self.serving.add(task)
            task.add_done_callback(self.serving.discard)
            task.add_done_callback(self._places.leaves)
            self._places.arrives(task, address, task.cancel)
            await asyncio.sleep(0)  # it begins before another one can end it, so it closes its connection

    def let_in(self, conn):
        """The peer on `conn` is no stranger any more, so it makes no room for others (v2 §9.1)."""
        self._places.knows(self._place_of.get(conn))

    def stopped_here(self, conn, error) -> bool:
        """A local shutdown keeps the connection's place until its task ends. Eviction removes it first."""
        place = self._place_of.get(conn)  # none if this side dialled
        if place is None:
            return isinstance(error, asyncio.CancelledError)
        # On a persistent session the cancelled task closes the connection, so its transfers see Lost.
        return self._places.has(place) and place.cancelling() > 0

    async def _serve_one(self, incoming):
        conn = watch = None
        try:
            async with asyncio.timeout(FIRST_MESSAGE):
                conn = await (await incoming.accept()).connect()
                peer = conn.remote_id().to_bytes().hex()
                self._place_of[conn] = place = asyncio.current_task()
                if not self._places.connects(place, peer, bool(self.trust.paired(peer))):
                    return
                watch = self._watch(conn, peer)
                conn.set_max_concurrent_uni_streams(v2.INCOMING_STREAMS)
                if conn.alpn() != v2.ALPN:
                    control = Control(await conn.accept_bi())
            if conn.alpn() == v2.ALPN:
                return await receive_v2.serve(self, conn)
            await self._answer(conn, peer, control)
        except (Malformed, Lost, EOFError, TimeoutError, iroh.IrohError) as e:
            self.report({"event": "ended", "by": type(e).__name__, "what": str(e)})
        except Exception as e:
            self.report({"event": "error", "kind": type(e).__name__, "what": str(e)})
        finally:
            if conn:
                conn.close(0, b"")
            if watch:
                await watch.stop()

    async def _answer(self, conn, peer, control):
        caps, challenge = None, None
        while True:
            try:
                message = await control.receive(FIRST_MESSAGE if caps is None else 2 * FIRST_MESSAGE)
            except EOFError:
                return
            kind = message["type"]
            if message.get("protocol", rules.PROTOCOL) != rules.PROTOCOL:
                named = {k: v for k, v in message.items() if k == "transfer_id"}
                await control.send({"type": "decline", **named, "reason": "unsupported"})
            elif kind == "probe":
                shown = self.inbox and await self.open_to(peer, conn)
                profile = {"type": "profile", "protocol": 1, "capabilities": CAPS, **ABOUT}
                refused = {"type": "refused", "reason": "not_discoverable"}
                await control.send(profile if shown else refused)
                return await self._linger(conn, control)
            elif kind == "hello":
                caps, challenge = set(message["capabilities"]), secrets.token_hex(32)
                # Its labels are no reason to wait.
                about = ABOUT if self.inbox and await self.open_to(peer, conn, 0) else {}
                await control.send({
                    "type": "hello", "protocol": rules.PROTOCOL, "capabilities": CAPS,
                    "challenge": challenge, **about,
                })  # fmt: skip
            elif kind == "delivery_check" and caps is not None:
                await self._recover_one(peer, message["delivery_id"])
                await control.send(self._delivery_status(peer, message["delivery_id"]))
            elif kind == "offer" or kind == "fetch" and caps is not None:
                regarding = {"transfer_id": message["transfer_id"]} if kind == "offer" else {}
                try:
                    used, challenge = challenge, None  # one challenge, one proof
                    paired = self.trust.paired(peer)
                    token, record = await self._check_proof(message, used, peer, conn)
                    ways = Ways(self, token, paired)
                    if kind == "fetch":
                        return await self._share(conn, peer, control, message, ways, record)
                    delivery = message.get("delivery_id", message["transfer_id"])
                    into = Path(record["target"]) if record else self.inbox
                    assert into  # without an inbox, only a token lets an offer in
                    place = short_hash(str(into.resolve()), bool(record))
                    with self._use(token, record, peer, delivery) as spend:
                        await self._receive(
                            conn, peer, control, message, into, caps or set(), place,
                            spend, ways, self.ask,
                        )  # fmt: skip
                    return
                except Declined as declined:
                    self.report({"event": "declined", "from": peer, "reason": declined.reason})
                    await control.send({"type": "decline", **regarding, "reason": declined.reason})
            else:
                raise Malformed(f"{kind} is not expected here")

    async def _check_proof(self, message, challenge, peer, conn) -> tuple:
        """The token's id and record, or two Nones for a stranger who may ask the person."""
        operation = message["type"]
        if "auth" not in message:
            asks = operation == "offer" and self.inbox and self.ask
            if asks and await self.open_to(peer, conn):
                return None, None
            raise Declined("unauthorized")
        auth = message["auth"]
        lines = self.store.read("tokens", auth["token_id"])
        if challenge is None or not lines or "token" not in lines[0]:
            raise Declined("token_invalid")
        record = lines[0]
        secret = rules.token_secret(record["token"])
        mac = rules.token_mac(secret, challenge, self.id, peer, operation)
        if not rules.same_mac(mac, auth["mac"]):
            raise Declined("token_invalid")
        # Restricted grants require v2 proofs.
        self._admit(record, operation, theirs="first_peer" not in record)
        return auth["token_id"], record

    @staticmethod
    def _admit(record, operation, theirs=True):
        """What a right proof still has to pass, in both versions. `theirs`: no other peer has the token."""
        if not theirs or record["grant"] != {"offer": "push", "fetch": "pull"}[operation]:
            raise Declined("token_invalid")
        if record["expires_at"] is not None and time.time() >= record["expires_at"]:
            raise Declined("token_expired")

    def _spent(self, token) -> tuple[dict, dict]:
        """The uses and bytes folded away, and the sizes paid by each recent use."""
        folded, uses = {"uses": 0, "bytes": 0}, {}
        for line in self.store.read("tokens", token)[1:]:
            if "folded" in line:
                folded = line["folded"]
            elif "use" in line:
                uses.setdefault(tuple(line["use"]), {}).update(line.get("sizes", {}))
        return folded, uses

    def _still_good(self, token, record, peer, delivery) -> bool:
        """Whether the token has something left, or `peer` already spent a use of it on this delivery."""
        folded, uses = self._spent(token)
        limit, budget = record["max_uses"], record.get("max_total_bytes")
        spent = folded["bytes"] + sum(sum(paid.values()) for paid in uses.values())
        left = (limit is None or folded["uses"] + len(uses) < limit) and (budget is None or spent < budget)
        return left or (peer, delivery) in uses

    @contextmanager
    def _counting(self, token, peer, delivery, id):
        """Counts an item of unknown length in steps (v2 §8.4). Yields what to call before more bytes are kept."""
        record = self.store.read("tokens", token) if token else [{}]
        if not record:
            raise ItemFailed("not_saved")  # revoked before the stream opened
        budget = record[0].get("max_total_bytes")
        if budget is None:
            yield lambda n: None
            return
        key = (peer, delivery)
        before = booked = self._spent(token)[1].get(key, {}).get(id, 0)
        came = 0

        def count(n):
            nonlocal booked, came
            if came + n > booked:
                with self.store.lock.where_supported():
                    folded, uses = self._spent(token)
                    spent = folded["bytes"] + sum(sum(paid.values()) for paid in uses.values())
                    left, more = budget - spent - self._bytes_held.get(token, 0), came + n - booked
                    booking = booked + max(more, min(STEP, left))
                    # A revoked token has no lines left, so it says so before anything is too large.
                    if not self.store.read("tokens", token):
                        raise ItemFailed("not_saved")
                    if more > left:
                        raise ItemFailed("too_large")
                    self._note_use(token, key, {id: booking})
                booked = booking
            came += n

        try:
            yield count
        finally:
            # What was booked ahead comes back. After a crash it stays counted, never too little.
            if booked > max(before, came):
                with suppress(OSError):
                    self._note_use(token, key, {id: max(before, came)})

    @contextmanager
    def _use(self, token, record, peer, delivery, items=()):
        """Reserves a use of the token for a delivery (§3.4). Yields what spends it."""
        limit, key = record and record["max_uses"], (peer, delivery)
        budget = record and record.get("max_total_bytes")

        if limit is None and budget is None:
            yield lambda accepted=None: None
            return
        held = self._uses_held.setdefault(token, Counter())

        def charge(accepted=None, *, reserving=False):
            """What this delivery still owes. Another process may spend while the person decides."""
            folded, uses = self._spent(token)
            if limit is not None and key not in uses:
                if folded["uses"] + len(uses) >= limit:
                    raise Declined("token_used_up")
                if reserving and key not in held and folded["uses"] + len(uses.keys() | held.keys()) >= limit:
                    raise Declined("busy")
            sizes, needed = {}, 0
            if budget is None:
                return key not in uses, sizes, needed
            selected = None if accepted is None else set(accepted)
            total = folded["bytes"] + sum(sum(paid.values()) for paid in uses.values())
            paid = uses.get(key, {})
            for item in items:
                if selected is not None and item["id"] not in selected:
                    continue
                if item["kind"] == "file" and "size" not in item and not paid.get(item["id"]):
                    needed += 1  # hold its first byte during consent, then count as it arrives
                if item["id"] in paid:
                    continue
                sizes[item["id"]] = item.get("size", 0)
            needed += sum(sizes.values())
            if total + needed > budget:
                raise Declined("token_used_up")
            if reserving and total + needed + self._bytes_held.get(token, 0) > budget:
                raise Declined("busy")
            return key not in uses, sizes, needed

        _, _, reserved = charge(reserving=True)
        self._bytes_held[token] = self._bytes_held.get(token, 0) + reserved
        held[key] += 1

        def spend(accepted=None):
            nonlocal reserved
            with self.store.lock.where_supported():
                if not self.store.read("tokens", token):
                    raise Declined("token_invalid")  # revoked meanwhile
                new, sizes, _ = charge(accepted)
                if new or sizes:
                    self._note_use(token, key, sizes)
            self._bytes_held[token] -= reserved
            reserved = 0

        try:
            yield spend
        finally:
            if reserved:
                self._bytes_held[token] -= reserved
            held[key] -= 1
            if not held[key]:
                del held[key]
            if not held:
                del self._bytes_held[token]

    def _note_use(self, token, key, sizes):
        """Writes a use down, unless the token is gone: a line would bring its file back."""
        with self.store.lock.where_supported():
            if self.store.read("tokens", token):
                self.store.append("tokens", token, {"use": key, "sizes": sizes})
                self._fold(token)

    def _fold(self, token):
        """Keeps the token's file small (§8): past KEPT_USES lines, the oldest uses become counts.
        A retry of a folded use is charged again, which errs on the safe side. Under the store's lock."""
        lines = self.store.read("tokens", token)
        if sum("use" in line for line in lines) <= 2 * KEPT_USES:
            return
        folded, uses = self._spent(token)
        # A running pipe still has to replace its advance booking with the actual byte count.
        old = [key for key in list(uses)[:-KEPT_USES] if key not in self._uses_held[token]]
        folded = {"uses": folded["uses"] + len(old),
                  "bytes": folded["bytes"] + sum(sum(uses.pop(k).values()) for k in old)}  # fmt: skip
        kept = [line for line in lines if "use" not in line and "folded" not in line]
        recent = [{"use": list(k), "sizes": sizes} for k, sizes in uses.items()]
        self.store.rewrite("tokens", token, [*kept, {"folded": folded}, *recent])

    def _delivery_status(self, peer, delivery) -> dict:
        out = {"type": "delivery_status", "delivery_id": delivery}
        if self._runs(peer, delivery):
            return out | {"state": "active"}
        known, results = self._remembered(peer, delivery)
        if not known:
            return out | {"state": "unknown"}
        return out | {"state": "ended", "items": list(results.values())}

    # --- The receiver ---

    def _remembered(self, peer, delivery) -> tuple[dict, dict]:
        """Where a delivery went and what identifies its items, and the results so far."""
        lines = self.store.read("deliveries", [peer, delivery])
        while lines and "place" not in lines[0]:
            del lines[0]  # it came after the record was deleted
        if not lines:
            return {}, {}
        firsts, results, unclear = {id: [*mark] for id, mark in lines[0]["items"].items()}, {}, set()
        for line in lines[1:]:
            if "place" in line:
                # Two processes once took it at the same moment. The first line counts, as the first offer
                # fixes the items (v2 §9.4). What the two say of an item in different ways proves nothing.
                same = line["place"] == lines[0]["place"]
                unclear |= {id for id, mark in firsts.items() if not same or line["items"].get(id) != mark}
                if line.get("by") != "grant":  # one of them asked a person, and then no grant finishes it
                    lines[0]["by"] = "person"
                continue
            if "retry" in line:  # what matched the first line; nothing else is taken since
                unclear.clear()
                continue
            if "by" in line:
                lines[0]["by"] = line["by"]
                continue
            if line["id"] in unclear or line["id"] not in firsts:
                continue
            # v2 notes the digest of what it saved: a later offer must not differ from it.
            if digest := line.pop("blake3", None):
                lines[0]["items"][line["id"]][1] = digest
            if line.pop("dropped", None):  # cancelled by its name, for good (v2 §6.7)
                lines[0].setdefault("dropped", set()).add(line["id"])
            if results.get(line["id"], {}).get("status") not in FINAL:
                results[line["id"]] = line
        if unclear:
            lines[0]["unclear"] = unclear
        return lines[0], results

    @staticmethod
    def _same_delivery(known, place, marks, snapshot=None) -> bool:
        """Whether these are items of the delivery in `known`, unchanged, and for one target. An
        offer in pages, with the digest `snapshot`, must name every item again (v2 §9.4)."""
        before = known.get("snapshot")
        if snapshot and (before != snapshot if before else len(known["items"]) != len(marks)):
            return False
        firsts = {id: known["items"].get(id) for id in marks}
        return known["place"] == place and all(
            first and first[0] == digest and not (b3 and first[1] and b3 != first[1])
            for first, (digest, b3) in zip(firsts.values(), marks.values())
        )

    def _retry(self, peer, delivery, known, *, grant=False):
        """A retry matches only the first offer. Its results count even if old ones were ambiguous."""
        if known.get("unclear"):
            self.store.append("deliveries", [peer, delivery], {"retry": True})
        # Remember a person's acceptance before returning, so no grant brings what they left out.
        if not grant and known.get("by") == "grant":
            self.store.append("deliveries", [peer, delivery], {"by": "person"})
            with open(self.store.file("deliveries", [peer, delivery]), "rb+") as f:
                os.fsync(f.fileno())

    def _remember(self, peer, delivery, place, marks, snapshot=None, by="person"):
        first = {"place": place, "items": marks} | ({"snapshot": snapshot} if snapshot else {})
        first |= {"by": by} if by == "grant" else {}
        try:
            self.store.begin("deliveries", [peer, delivery], first)
        except FileExistsError:
            # Another process took it (v2 §9.4), and may be about to write. Or a crash left no first line.
            time.sleep(0.05)
            with self.store.lock.where_supported():
                if self._remembered(peer, delivery)[0]:
                    raise Declined("busy") from None
                self.store.append("deliveries", [peer, delivery], first)
        # One that was slower than that wait wrote one too: then neither goes on, or only the other.
        if sum("place" in line for line in self.store.read("deliveries", [peer, delivery])) > 1:
            raise Declined("busy")
        # A person may still be asked about one that runs. A spent use needs its delivery for as
        # long as the token exists.
        runs = {file for file, lock in self._locks.items() if lock.locked()}
        uses = [line["use"] for token in self.store.all("tokens") for line in token[1:] if "use" in line]
        self.store.prune("deliveries", 500, runs | {self.store.file("deliveries", k) for k in uses})

    def _intend(self, inc: "Incoming", id, digest):
        """Stores each name that a finished file is about to get. Only this tells, after a crash,
        whether it was saved (v2 §9.3)."""

        def intend(target):
            path = inc.place / target.relative_to(inc.root) if inc.place else target
            line = {"of": inc.delivery, "id": id, "blake3": digest, "path": str(path)}
            self.store.append("intents", inc.delivery, line)

        return intend

    async def _reconcile(self, peer, delivery):
        """Finds out which files an attempt saved and did not note. Only while its lock is held."""
        key = [peer, delivery]
        if not (lines := self.store.read("intents", key)):
            return
        known, results = self._remembered(peer, delivery)
        for line in lines:
            over = results.get(line["id"], {}).get("status") in FINAL
            if not known or over or line["id"] in known.get("dropped", ()):
                continue
            if await asyncio.to_thread(holds, line["path"], line["blake3"]):
                saved = {"id": line["id"], "status": "saved"}
                self.store.append("deliveries", key, saved | {"blake3": line["blake3"]})
        self.store.remove("intents", key)

    async def _recover_one(self, peer, delivery):
        lock = self._lock(peer, delivery)
        if lock.locked() or not self.store.file("intents", [peer, delivery]).exists():
            return
        try:
            async with asyncio.timeout(0):
                await lock.acquire()
        except (TimeoutError, Declined):
            return  # it runs in another process
        try:
            await self._reconcile(peer, delivery)
        finally:
            lock.release()

    async def _recover(self):
        for lines in self.store.all("intents"):
            if lines:
                await self._recover_one(*lines[0]["of"])

    async def _linger(self, conn, control, on_cancel=lambda: None):
        """Keeps the connection until the other side closes it, or for 15 seconds."""
        with suppress(TimeoutError, Lost, Malformed, iroh.IrohError):
            async with asyncio.timeout(LINGER):
                with suppress(EOFError):
                    while (await control.receive())["type"] != "cancel":
                        pass
                    on_cancel()
                await conn.closed()

    async def _receive(self, conn, peer, control, offer, into, caps, place, spend, ways, ask=None) -> dict:
        """Answers an offer, saves what comes and confirms it. Returns the results by id."""
        transfer, delivery = offer["transfer_id"], offer.get("delivery_id", offer["transfer_id"])
        lock, ours = self._lock(peer, delivery), False
        results = None

        async def turn():
            nonlocal ours
            ours = await lock.acquire()
            return True

        try:
            if await self._until_cancel(control, transfer, turn(), ways, waits=True):
                try:
                    await self._reconcile(peer, delivery)
                    results = await self._receive_one(
                        conn, peer, control, offer, delivery, into, caps, place, spend, ways, ask
                    )
                finally:
                    await self._reconcile(peer, delivery)
        finally:
            if ours:  # also if this was cancelled as its turn came
                lock.release()
        if results is None:  # cancelled before the answer
            if ways.over():
                await self._linger(conn, control)
            return {i["id"]: {"id": i["id"], "status": "cancelled"} for i in offer["items"]}
        return results

    async def _receive_one(self, conn, peer, control, offer, delivery, into, caps, place, spend, ways, ask):
        transfer, items = offer["transfer_id"], {i["id"]: i for i in offer["items"]}
        marks = {id: [rules.item_digest(i), i.get("blake3")] for id, i in items.items()}
        known, before = self._remembered(peer, delivery)
        if known and not self._same_delivery(known, place, marks):
            raise Declined("delivery_conflict")
        if known or ways.token:
            self.let_in(conn)
        results = {id: before[id] for id in items if before.get(id, {}).get("status") in FINAL}

        def settle(id, status, reason=None):
            results[id] = {"id": id, "status": status} | ({"reason": reason} if reason else {})
            self.store.append("deliveries", [peer, delivery], results[id])

        into.mkdir(parents=True, exist_ok=True)
        root = into.resolve()

        def welcome(item):
            if item["kind"] == "text":
                return True
            return (
                item["kind"] in ("file", "dir")
                and rules.path_ok(item["path"])
                and not (os.name == "nt" and rules.too_long(str(root), item["path"]))
            )

        wanted, refused = [], []
        for item in items.values():
            if item["id"] not in results:
                (wanted if welcome(item) else refused).append(item)
        if not wanted and not results:
            raise Declined("unsupported")

        # What an earlier attempt left here, and the room this one needs.
        self._prune_partials(root)
        files = {i["id"]: i for i in wanted if i["kind"] == "file"}
        partials = {id: self._partial(root, peer, delivery, i) for id, i in files.items()}
        starts, accept, held = {}, [], {id: i.get("size", 0) for id, i in files.items()}
        for item in wanted:
            entry = {"id": item["id"]}
            partial = partials.get(item["id"])
            have = partial.stat().st_size if partial and partial.exists() else 0
            if partial and 0 < have <= item.get("size", 0) and "resume" in caps:
                hasher = await asyncio.to_thread(hash_start, partial, have)
                starts[item["id"]] = (have, hasher)
                held[item["id"]] -= on_disk(partial)
                entry |= {"offset": have, "prefix_blake3": hasher.hexdigest()}
            accept.append(entry)
        total = sum(i.get("size", 0) for i in files.values())
        limit = 2**64 - 1 if self.max_bytes is None else self.max_bytes

        def check_room():
            if total > limit:
                raise Declined("too_large")
            if not self._fits(root, held):
                raise Declined("storage_full")

        def drop_partials():
            for partial in partials.values():
                partial.unlink(missing_ok=True)
            with suppress(OSError):  # others are in there, or it is gone
                (root / rules.PARTIALS).rmdir()

        check_room()
        if wanted:
            with self._places.prompt(ask and not (ways.token or ways.paired or known)):
                yes = not ask or await self._until_cancel(control, transfer, ask(offer), ways, waits=True)
            if yes is None:
                return None
            if reason := ways.ended():
                raise Declined(reason)
            if self.cancelled.is_set():
                return await say_cancel(control, transfer)
            if not yes:
                raise Declined("user_declined")
            self.let_in(conn)
            check_room()  # the answer may have taken a while
        key = object()
        self._room_held[key] = root.stat().st_dev, held
        arrived = True
        try:
            if wanted:
                if not known:
                    self._remember(peer, delivery, place, marks)
                else:
                    self._retry(peer, delivery, known)
                spend()
                await control.send({"type": "accept", "transfer_id": transfer, "items": accept})
                with_path = [i for i in wanted if "path" in i]
                names = rules.without_clashes([i["path"] for i in with_path])
                names = {i["id"]: name for i, name in zip(with_path, names)}
                for item in wanted:
                    if item["kind"] != "file":
                        settle(item["id"], *self._save_inline(root, item, names.get(item["id"])))
                if files:
                    arrived = await self._until_cancel(control, transfer, self._take_files(
                        conn, Incoming(transfer, root, files, partials, starts, names, held,
                                       limit - total, settle, [peer, delivery]),
                    ), ways)  # fmt: skip
            for item in refused:
                settle(item["id"], "skipped")
        except Lost:
            for id in files.keys() - results.keys():
                settle(id, "failed", "not_received")
            raise
        finally:
            del self._room_held[key]
        for id in items.keys() - results.keys():
            settle(id, *(["failed", "not_received"] if arrived else ["cancelled"]))
        if not arrived or all(results[id]["status"] == "saved" for id in files):
            drop_partials()
        answer = [results[id] for id in items]
        await control.send({"type": "complete", "transfer_id": transfer, "items": answer})
        self.report({
            "event": "received", "from": peer, "delivery_id": delivery, "into": str(root),
            "items": answer, "resumed": {id: have for id, (have, _) in starts.items()},
        })  # fmt: skip
        await self._linger(conn, control, drop_partials)
        return results

    async def _until_cancel(self, control, transfer, work, ways, waits=False):
        """What `work` returns, or None once either side cancels.

        An offer that still `waits` for its answer is declined when its token is revoked (§3.4) or its
        peer unpaired.
        """
        work = asyncio.ensure_future(work)
        stopped = asyncio.create_task(ways.wait())
        # A cancel and the resets it caused may come together. This must then not swallow it.
        tasks = [work, stopped, asyncio.create_task(control.arrival())]
        try:
            await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
            if work.done():
                return work.result()
            if stopped.done():
                if waits and (reason := ways.ended()):
                    raise Declined(reason)
                return await say_cancel(control, transfer)
            try:
                message = await control.receive()
            except EOFError:
                raise Lost from None  # the sender must keep its side open (§3.1)
            if message["type"] != "cancel" or message["transfer_id"] != transfer:
                raise Malformed("not expected during a transfer")
            return None
        finally:
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)

    async def _take_files(self, conn, inc: Incoming) -> bool:
        """Takes one data stream per accepted file. Every file whose header came gets a result."""
        waiting = dict(inc.files)

        async def take(stream):
            try:
                tid, id, offset, length = await rules.read_data_header(stream.read)
                if tid != inc.transfer or id not in waiting:
                    raise ItemFailed("not_received")
            except (ItemFailed, EOFError, iroh.IrohError):
                with suppress(iroh.IrohError):
                    await stream.stop(0)
                return  # the file it was for is "not_received" in the end (§3.3)
            item, partial = waiting.pop(id), inc.partials[id]
            if not offset:  # the old part goes, if there was one
                inc.held[id] = item.get("size", 0)
            try:
                start, hasher = inc.starts.get(id, (0, None)) if offset else (0, blake3())
                if offset != start:
                    raise ItemFailed("not_received")
                partials_in(inc.root)
                with open(partial, "r+b" if offset else "wb", buffering=0) as f:
                    f.seek(offset)
                    write = self._writer(f, inc, item)
                    await rules.read_file_body(stream.read, length, item, offset, hasher, write)
                    await to_disk(lambda: os.fsync(f.fileno()), partial)
                # Nothing from here to the return waits, so a cancel cannot come in between.
                intend = self._intend(inc, id, hasher.hexdigest())
                self._move(partial, inc.root, inc.names[id], intend)
                inc.held.pop(id, None)
                return inc.settle(id, "saved")
            except ItemFailed as e:
                reason = e.reason
            except iroh.IrohError:
                reason = "not_received"
            except OSError as e:
                reason = "storage_full" if e.errno == errno.ENOSPC else "not_saved"
            if reason != "not_received" or "size" not in item:
                partial.unlink(missing_ok=True)
            inc.held.pop(id, None)
            with suppress(iroh.IrohError):
                await stream.stop(0)
            inc.settle(id, "failed", reason)

        try:
            async with asyncio.TaskGroup() as group:
                for _ in inc.files:
                    group.create_task(take(await conn.accept_uni()))
        except* iroh.IrohError as e:
            raise Lost from e
        if conn.close_reason():
            raise Lost
        return True

    def _room(self, root) -> int:
        return self.free(root) - self._still_to_write(root.stat().st_dev)

    def _still_to_write(self, drive) -> int:
        return sum(sum(held.values()) for on, held in self._room_held.values() if on == drive)

    @staticmethod
    def _process_writes(drive) -> int:
        """What every peer of this process may still write on a drive."""
        return sum(peer._still_to_write(drive) for peer in PEERS)

    def _fits(self, root, held) -> bool:
        need = sum(held.values())
        return not need or need <= self._room(root)

    def _writer(self, file, inc: Incoming, item):
        id, held = item["id"], inc.held

        def write(data):
            if "size" not in item:
                if len(data) > inc.spare:
                    raise ItemFailed("too_large")
                inc.spare -= len(data)
                while held[id] < len(data):
                    step = min(STEP, self._room(inc.root))
                    if step <= 0:
                        raise ItemFailed("storage_full")
                    held[id] += step
            rules.write_all(file, data)
            held[id] = max(0, held[id] - len(data))

        return write

    @staticmethod
    def _partial(root, peer, delivery, item) -> Path:
        end = "part" if "size" in item else "pipe"
        name = f"{short_hash(peer, delivery)}-{short_hash(item['id'])}.{end}"
        return root / rules.PARTIALS / name

    @staticmethod
    def _prune_partials(root):
        if is_link(root / rules.PARTIALS):
            return
        transfers = {}
        folder = root / rules.PARTIALS
        for file in [*folder.glob("*.part"), *folder.glob("*.pipe")]:
            with suppress(OSError):
                # A crash in the middle of `_move` left this as a second name of the saved file.
                # What is written here must not change that one.
                if file.stat().st_nlink > 1:
                    file.unlink()
                    continue
            transfers.setdefault(file.name[:32], []).append(file)
        now = time.time()
        newest = {k: max(_modified(f, now) for f in files) for k, files in transfers.items()}
        kept = sorted(newest, key=newest.__getitem__, reverse=True)[:KEPT_PARTIALS]
        for key, files in transfers.items():
            all_go = key not in kept or newest[key][1] < now - KEPT_DAYS * 86400
            for file in files:
                with suppress(OSError):  # in use, or gone
                    if all_go or (file.suffix == ".pipe" and file.stat().st_mtime < now - KEPT_PIPE):
                        file.unlink()

    @staticmethod
    def _move(source: Path, root: Path, name: str, intend=lambda target: None):
        """Gives a finished file its final name, and never replaces another file. `intend` hears
        each name before it is tried."""
        *folders, name = name.split("/")
        folder = folder_below(root, folders)
        marked = mark(source)
        # shortcut: reads the folder for every file, quick up to some thousand files in one
        taken = set() if os.name == "nt" else {rules.fold(n) for n in os.listdir(folder)}
        n = 1
        while True:
            target = folder / rules.numbered(name, n)
            n += 1
            if rules.fold(target.name) in taken or os.path.lexists(target):
                continue
            intend(target)
            try:
                if os.name == "nt":
                    os.rename(source, target)  # fails if the name is taken, on Windows only
                else:
                    os.link(source, target)
                    # The final name commits the save. Cleanup can retry a leftover partial link.
                    with suppress(OSError):
                        os.unlink(source)
            except FileExistsError:
                continue
            # The name, and that of each new folder on the way, must outlast a power cut before
            # the caller says `saved`. Windows cannot sync a folder.
            # The file has its name now: an error would fail it, and a retry would save it twice.
            if os.name == "posix":
                with suppress(OSError):
                    for at in [folder, *(root / up for up in folder.relative_to(root).parents)]:
                        fd = os.open(at, os.O_RDONLY)
                        try:
                            os.fsync(fd)
                        finally:
                            os.close(fd)
            if not marked:
                # Tell the receiver every time. Even under -W error the file is already saved.
                with warnings.catch_warnings(action="always", category=UserWarning):
                    warnings.warn(
                        f"Saved without a download mark, which this disk cannot store: {str(target)!r}",
                        stacklevel=2,
                    )
            return

    @staticmethod
    def _save_link(root, item, name) -> tuple:
        """Makes a link whose target was checked (§11.4), in a folder that it holds open, and
        never in place of anything."""
        *folders, name = name.split("/")
        try:
            folder = folder_held(root, folders)
        except OSError:
            return "failed", "not_saved"
        try:
            for n in range(1, 10_000):
                with suppress(FileExistsError):
                    os.symlink(item["x-target"], rules.numbered(name, n), dir_fd=folder)
                    return ("saved",)
            return "failed", "not_saved"
        except OSError:
            return "failed", "not_saved"
        finally:
            os.close(folder)

    def _save_inline(self, root, item, name) -> tuple:
        try:
            if item["kind"] == "dir":
                folder_below(root, name.split("/"))
            else:
                draft = partials_in(root) / f"{secrets.token_hex(16)}.txt"
                try:
                    with open(draft, "wb") as f:
                        f.write(item["text"].encode())
                        f.flush()
                        os.fsync(f.fileno())
                    self._move(draft, root, "message.txt")
                finally:
                    with suppress(OSError):  # it has its final name, unless that failed
                        draft.unlink()
            return ("saved",)
        except OSError as e:
            return "failed", "storage_full" if e.errno == errno.ENOSPC else "not_saved"

    # --- The sender ---

    async def _share(self, conn, peer, control, fetch, ways, record):
        """Answers a `fetch` whose proof is good."""
        try:
            items, sources = await asyncio.to_thread(collect, [record["target"]], record["text"])
        except (OSError, ValueError):
            raise Declined("internal") from None
        mark, key = short_hash(items), [ways.token, peer]
        lines = self.store.read("shares", key)
        offered = {line["delivery"]: line["mark"] for line in lines if "mark" in line}
        delivery = fetch.get("delivery_id")
        if not delivery and lines and "mark" in lines[-1]:
            delivery = lines[-1]["delivery"]  # the last offer got no answer, so it may be lost
        new = offered.get(delivery) != mark
        if new:
            delivery = secrets.token_hex(16)
        event = {"event": "shared", "to": peer, "delivery_id": delivery}
        with self._use(ways.token, record, peer, delivery) as spend:

            def answered(kind):
                self.store.append("shares", key, {"answered": delivery})
                if kind not in ("decline", "cancel"):  # nothing leaves after these
                    spend()

            async with self._lock("share", peer, delivery):
                if reason := ways.ended():  # while this read the files and waited
                    raise Declined(reason)
                self.let_in(conn)
                if new:
                    self.store.append("shares", key, {"delivery": delivery, "mark": mark})
                if record["text"] is not None:
                    spend()  # the offer itself shows the text
                try:
                    results, starts, _ = await self._send(conn, control, {}, items, sources, delivery, ways, answered)
                    self.report(event | {"items": list(results.values()), "resumed": starts})
                except Declined as declined:
                    self.report(event | {"declined": declined.reason})

    def _unconfirmed(self, delivery) -> set:
        """Items that were sent in full and have had no result since."""
        out = set()
        for line in self.store.read("sent", delivery):
            out.add(line["sent"]) if "sent" in line else out.difference_update(line["results"])
        return out

    async def _send(
        self, conn, control, auth, items, sources, delivery, ways, answered=lambda kind: None
    ) -> tuple[dict, dict, bool]:
        """Offers the items and sends what is accepted.

        Returns the results by id, the offset each file went on from, and whether a cancel
        stopped anything.
        """
        transfer = secrets.token_hex(16)
        await control.send({
            "type": "offer", "protocol": rules.PROTOCOL, "transfer_id": transfer,
            "delivery_id": delivery, "sender": ABOUT, **auth, "items": items,
        })  # fmt: skip
        items = {i["id"]: i for i in items}
        tasks, starts, accepted, cancelled = [], {}, False, False
        stopped = asyncio.create_task(ways.wait())
        heard, deadline = None, time.monotonic() + ANSWER
        try:
            while True:
                heard = heard or asyncio.create_task(control.receive())
                running = [t for t in tasks if not t.done()]
                done, _ = await asyncio.wait(
                    {heard, *running} | (set() if cancelled else {stopped}),
                    timeout=None if running else max(0, deadline - time.monotonic()),
                    return_when=asyncio.FIRST_COMPLETED,
                )
                if not done:
                    raise Lost
                if not cancelled:
                    deadline = time.monotonic() + ANSWER
                if stopped in done:
                    cancelled = True
                    await say_cancel(control, transfer)
                elif heard in done:
                    message, heard = heard.result(), None
                    kind = message["type"]
                    if message.get("transfer_id", transfer) != transfer:
                        raise Malformed("another transfer")
                    if kind == "accept" and not accepted and not cancelled and ways.over():
                        cancelled = True
                        await say_cancel(control, transfer)
                        answered("cancel")
                    elif not accepted and kind in ("accept", "complete", "decline"):
                        answered(kind)
                    if kind == "decline" and not accepted:
                        raise Declined(message["reason"])
                    elif kind == "complete":
                        results = {r["id"]: r for r in message["items"]}
                        if results.keys() != items.keys():
                            raise Malformed("complete does not name every item once")
                        self.store.append("sent", delivery, {"results": list(results)})
                        for r in results.values():
                            if r["status"] == "failed":
                                r.setdefault("reason", "not_saved")
                            if cancelled and r.get("reason") == "not_received":
                                r["status"] = "cancelled"
                                del r["reason"]
                        saved = all(r["status"] in FINAL for r in results.values())
                        return results, starts, cancelled and not saved
                    elif kind == "cancel":
                        cancelled = True
                        if not accepted:
                            raise Lost
                    elif kind == "accept" and not accepted:
                        accepted = True
                        self._check_accept(message["items"], items)
                        gate = asyncio.Semaphore(4)
                        for a in message["items"]:
                            item = items[a["id"]]
                            if item["kind"] != "file":
                                self.store.append("sent", delivery, {"sent": a["id"]})
                            elif not cancelled:
                                tasks.append(asyncio.create_task(self._send_file(
                                    conn, gate, transfer, item, sources[a["id"]],
                                    a.get("offset", 0), a.get("prefix_blake3"), starts, delivery,
                                )))  # fmt: skip
                    elif kind != "progress":
                        raise Malformed("not expected during a transfer")
                if cancelled:
                    # Before `accept`, a moment is enough: it lets the cancel get through.
                    deadline = time.monotonic() + (LINGER if accepted else 1)
                    for task in tasks:
                        task.cancel()
                    await asyncio.gather(*tasks, return_exceptions=True)
        except (Lost, EOFError):
            if not cancelled:
                raise Lost from None
            unsure = self._unconfirmed(delivery)
            return {id: {"id": id, "status": "unconfirmed" if id in unsure else "cancelled"}
                    for id in items}, starts, True  # fmt: skip
        finally:
            for task in (*tasks, stopped, heard):
                if task:
                    task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)

    @staticmethod
    def _check_accept(accept, items):
        for a in accept:
            item, offset = items.get(a["id"]), a.get("offset", 0)
            if not item or offset > item.get("size", 0) or offset and "prefix_blake3" not in a:
                raise Malformed("bad accept")

    async def _send_file(self, conn, gate, transfer, item, source, offset, prefix, starts, delivery):
        async with gate:
            try:
                stream = await conn.open_uni()
            except iroh.IrohError:
                return
            try:
                with open(source, "rb") as f:
                    still_there(source)
                    stat = os.fstat(f.fileno())
                    if (stat.st_size, modified_ms(stat)) != (item["size"], item.get("modified_ms")):
                        raise OSError("the file changed")
                    hasher = blake3()
                    if offset:
                        hasher = await asyncio.to_thread(hash_start, source, offset)
                        if hasher.hexdigest() != prefix:
                            offset, hasher = 0, blake3()
                    starts[item["id"]] = offset
                    f.seek(offset)
                    left = item["size"] - offset
                    await stream.write_all(rules.data_header(transfer, item["id"], offset, left))
                    while left:
                        data = f.read(min(left, rules.CHUNK))
                        if not data:
                            raise OSError("the file got shorter")
                        hasher.update(data)
                        await stream.write_all(data)
                        left -= len(data)
                    if f.read(1):
                        raise OSError("the file grew")
                # Noted before the last bytes leave: from then on the file may have arrived.
                self.store.append("sent", delivery, {"sent": item["id"]})
                await stream.write_all(hasher.digest())
                await stream.finish()
            except (OSError, asyncio.CancelledError) as e:
                with suppress(iroh.IrohError):
                    await stream.reset(0)
                if isinstance(e, asyncio.CancelledError):
                    raise
            except iroh.IrohError:
                pass  # the receiver stopped reading this file, or the connection is gone

    # --- The holder: dialling a link ---

    async def _connect(self, link, alpn):
        addr = iroh.EndpointAddr(iroh.EndpointId.from_string(link.peer), None, link.addrs)
        try:
            async with asyncio.timeout(FIRST_MESSAGE):
                conn = await self.endpoint.connect(addr, alpn)
        except (iroh.IrohError, TimeoutError) as e:
            raise Lost from e
        conn.set_max_concurrent_uni_streams(v2.INCOMING_STREAMS)
        return conn

    async def _dial(self, link):
        conn = await self._connect(link, rules.ALPN)
        try:
            return conn, Control(await conn.open_bi())
        except iroh.IrohError as e:
            raise Lost from e

    async def _hello(self, control) -> dict:
        await control.send({
            "type": "hello", "protocol": rules.PROTOCOL, "capabilities": CAPS, **ABOUT,
        })  # fmt: skip
        hello = await control.receive(FIRST_MESSAGE)
        if hello["type"] == "decline":
            raise Declined(hello["reason"])
        if hello["type"] != "hello" or hello["protocol"] != rules.PROTOCOL:
            raise Malformed("no hello")
        return hello

    def _auth(self, link, hello, operation) -> dict:
        if not link.token or "token" not in hello["capabilities"] or "challenge" not in hello:
            return {}
        secret = rules.token_secret(link.token)
        mac = rules.token_mac(secret, hello["challenge"], link.peer, self.id, operation)
        return {"auth": {"token_id": rules.token_id(secret), "mac": mac}}

    async def _keep_trying(self, link, attempt):
        """Runs `attempt(conn, control, hello)`, and again with growing waits while it may help."""
        for number in range(1, self.attempts + 1):
            conn = None
            try:
                conn, control = await self._dial(link)
                return await attempt(conn, control, await self._hello(control))
            except (Lost, EOFError, Declined) as e:
                reason = getattr(e, "reason", "connection_lost")
                if reason not in ("connection_lost", "busy") or number == self.attempts:
                    raise
                if self.cancelled.is_set():
                    raise
                self.report({"event": "retrying", "after": reason})
            finally:
                if conn:
                    conn.close(0, b"")
            await asyncio.sleep(min(2 ** (number - 1), 15))

    async def check(self, link, delivery) -> dict:
        """What the receiver remembers of a delivery."""

        async def attempt(conn, control, hello):
            return await self._check(control, hello, delivery)

        return await self._keep_trying(link, attempt)

    async def _check(self, control, hello, delivery) -> dict:
        if "delivery" not in hello["capabilities"]:
            raise AskPerson("the receiver does not remember deliveries")
        await control.send({"type": "delivery_check", "delivery_id": delivery})
        status = await control.receive(FIRST_MESSAGE)
        if status["type"] != "delivery_status" or status["delivery_id"] != delivery:
            raise Malformed("no delivery_status")
        return status

    async def push(self, link, paths, text=None, delivery=None, accept_copy=False) -> dict:
        """Sends, and goes on after a cut. Returns what is known of each item (§3.2)."""
        items, sources = await asyncio.to_thread(collect, paths, text)
        # The same files to the same link are the same delivery; a changed file makes a new one.
        # The token is part of it, because a delivery cannot move to another token's folder.
        token = link.token and rules.token_id(rules.token_secret(link.token))
        delivery = delivery or short_hash(link.peer, token, items)
        results, resumed, hash_retried = {}, {}, set()
        ways = Ways(self, None, self.trust.paired(link.peer))
        started = cancelled = False

        def again(id) -> bool:
            reason = results.get(id, {"reason": "not_received"}).get("reason")
            return reason == "not_received" or reason == "hash_mismatch" and id not in hash_retried

        async def attempt(conn, control, hello):
            nonlocal started, cancelled
            unsure = self._unconfirmed(delivery)
            if unsure and not accept_copy:
                status = await self._check(control, hello, delivery)
                if status["state"] == "active":
                    raise Declined("busy")
                told = {r["id"]: r for r in status.get("items", ())}
                if unsure - told.keys():
                    raise AskPerson("the receiver does not know whether this arrived")
                # A person who starts the command again wants what failed before to be sent again.
                results.update({
                    id: r for id, r in told.items() if started or r["status"] in FINAL
                })  # fmt: skip
            started = True
            offered = [i for i in items if again(i["id"])]
            hash_retried.update(id for id, r in results.items() if r.get("reason") == "hash_mismatch")
            if offered:
                if ways.over():  # while this dialled, or waited to try again
                    cancelled = True
                    return
                auth = self._auth(link, hello, "offer")
                got, starts, cancelled = await self._send(conn, control, auth, offered, sources, delivery, ways)
                results.update(got)
                resumed.update(starts)

        ended = {}
        try:
            for _ in range(self.attempts):
                await self._keep_trying(link, attempt)
                if cancelled or not any(again(i["id"]) for i in items):
                    break
        except Declined as declined:
            ended = {"declined": declined.reason}
        except (Lost, EOFError):
            ended = {"reason": "connection_lost"}
        except Malformed as e:
            ended = {"reason": f"broken protocol: {e}"}
        unsure = self._unconfirmed(delivery)
        for id in (i["id"] for i in items):
            status = "unconfirmed" if id in unsure else "cancelled" if cancelled else "not_delivered"
            results.setdefault(id, {"id": id, "status": status})
        return {
            "delivery_id": delivery, **ended, "cancelled": cancelled,
            "items": named(items, results), "resumed": resumed,
        }  # fmt: skip

    async def fetch(self, link, into: Path, delivery=None, accept_new=False) -> dict:
        """Fetches, and goes on with the last fetch of this link into this folder."""
        root = str(Path(into).resolve())
        key = [link.peer, link.token, root]
        ways, out = Ways(self, None, self.trust.paired(link.peer)), {}

        async def attempt(conn, control, hello):
            if "fetch" not in hello["capabilities"]:
                raise Declined("unsupported")
            before = self.store.read("fetches", key)
            wanted = delivery or (before[-1]["delivery"] if before else None)
            await control.send({
                "type": "fetch", "protocol": rules.PROTOCOL,
                **({"delivery_id": wanted} if wanted else {}), **self._auth(link, hello, "fetch"),
            })  # fmt: skip
            offer = await control.receive(ANSWER)
            if offer["type"] == "decline":
                raise Declined(offer["reason"])
            if offer["type"] != "offer" or offer["protocol"] != rules.PROTOCOL:
                raise Malformed("no offer")
            offered = offer.get("delivery_id", offer["transfer_id"])
            try:
                if wanted and wanted != offered and not accept_new:
                    raise Declined("user_declined")
                self.store.append("fetches", key, {"delivery": offered})
                results = await self._receive(
                    conn, link.peer, control, offer, Path(into), set(hello["capabilities"]),
                    short_hash(root, "fetch"), lambda: None, ways,
                )  # fmt: skip
            except Declined as declined:
                await control.send({
                    "type": "decline", "transfer_id": offer["transfer_id"],
                    "reason": declined.reason,
                })  # fmt: skip
                await self._linger(conn, control)
                if declined.reason == "user_declined":
                    raise AskPerson("the share is not the one fetched before") from None
                raise
            out.update(delivery_id=offered, items=named(offer["items"], results))

        again = {"not_received", "hash_mismatch"}
        for _ in range(self.attempts):
            await self._keep_trying(link, attempt)
            if not any(r.get("reason") in again for r in out["items"]):
                break
            again = {"not_received"}  # a wrong digest is tried again once
        return out
