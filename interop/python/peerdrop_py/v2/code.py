"""Codes that people say to each other (§11.2), and what both sides keep so that nobody can try many
of them."""

import asyncio
import errno
import json
import os
import re
import secrets
import sys
import threading
import time
from contextlib import ExitStack, contextmanager, suppress
from functools import wraps
from pathlib import Path
from time import monotonic, sleep
from typing import NamedTuple

from blake3 import blake3

from ..rules import Declined
from . import pake

WORDS = (Path(__file__).parent / "words.txt").read_text("ascii").split()
SLOTS = range(1, 1000)
GUESSES = 3  # how often one code can be tried, whoever does it
LONGEST = 60 * 60  # seconds that a code works at most
NO_LOCKS = errno.ENOLCK, errno.ENOSYS, errno.ENOTSUP, errno.EOPNOTSUPP  # of a drive that has none
ABANDONED = 60 * 60  # seconds after which the lock file of a delivery goes, if nobody has the lock
ASK_AGAIN = 0.1  # seconds between two looks at the attempt of another process
PATIENCE = 10  # seconds that a step waits for one of another process
OPEN_FILES_STAY = os.name == "nt"  # whether nobody can replace a file while somebody reads it
BRIEF = 1  # seconds to try again where that is in the way
REMEMBER = 24 * 60 * 60  # seconds a joiner remembers what it tried: longer than any code works


class Code(NamedTuple):
    """Such as `417-abandon-zebra-useful`. The number is its slot, which everybody may see."""

    slot: int
    text: str
    locator: str | None = None  # with §11.12, what both devices look for at volunteers; public too

    def __repr__(self):
        return f"Code({self.slot}-***)"


def parse(typed: str, ring=False) -> Code:
    """Reads what a person typed: in capitals, with spaces, or both. A word that is not in the list
    costs no guess. `ring`: a code of §11.12, which has two numbers more."""
    parts = [p.lower() for p in re.split(r"[-\t\n\f\r ]+", typed) if p]
    numbers, words = parts[:-3], parts[-3:]
    if not typed.isascii() or len(numbers) != (3 if ring else 1) or not set(words) <= set(WORDS):
        raise ValueError("that is not a code")
    if not all(re.fullmatch("[1-9][0-9]{0,2}", n) for n in numbers):
        raise ValueError("that is not a code")
    return Code(int(numbers[-1]), "-".join(parts), "-".join(numbers) if ring else None)


class Admitted(NamedTuple):
    """The right to run one exchange for a code. The guess is counted already."""

    slot: int
    expires: float
    extension: str
    password: bytes


if sys.platform == "win32":
    import msvcrt

    def _try_lock(fd):
        msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)

    def _unlock(fd):
        msvcrt.locking(fd, msvcrt.LK_UNLCK, 1)
else:
    import fcntl

    def _try_lock(fd):
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def _unlock(fd):
        fcntl.flock(fd, fcntl.LOCK_UN)


def claim(file: Path) -> int | None:
    """Locks `file` until `release`, or None if somebody has it, in any process. Raises OSError on a drive
    without locks. The system frees it if this process dies."""
    fd = os.open(file, os.O_RDWR | os.O_CREAT, 0o600)
    try:
        _try_lock(fd)
    except (BlockingIOError, PermissionError):
        os.close(fd)
        return None
    except BaseException:
        os.close(fd)
        raise
    return fd


def release(fd: int):
    try:
        _unlock(fd)
    finally:
        os.close(fd)


class Turn(asyncio.Lock):
    """Held by the one attempt that may run for a delivery (§9.4), in all processes that use its store.

    On a drive without locks it holds off this process only, so one process has to answer for a store
    there. `locked` tells of this process, and `taken` of the others."""

    def __init__(self, file: Path):
        super().__init__()
        self.file, self._fd = file, -1

    async def acquire(self):
        """Waits without an end, so give it one. Declines if the drive fails."""
        await super().acquire()
        try:
            while (fd := self._claim()) is None:
                await asyncio.sleep(ASK_AGAIN)
        except OSError:
            super().release()
            raise Declined("busy") from None
        except BaseException:
            super().release()
            raise
        self._fd = fd
        return True

    def release(self):
        # First, or the next one here would meet this lock.
        fd, self._fd = self._fd, -1
        try:
            self._free(fd)
        finally:
            super().release()

    @classmethod
    def clear(cls, folder: Path):
        """Deletes old files that a crash or a look left. A long transfer has an old one too, which stays."""
        for file in folder.glob("*.lock"):
            with suppress(OSError):
                if file.stat().st_mtime < time.time() - ABANDONED and (fd := (turn := cls(file))._claim()) is not None:
                    turn._free(fd)

    def taken(self) -> bool:
        """Whether an attempt runs in another process. A look, which leaves nothing behind. Not while
        this process has the turn."""
        try:
            fd = self._claim(os.O_RDWR)
        except FileNotFoundError:
            return False
        if fd is None:
            return True
        os.close(fd)
        return False

    @contextmanager
    def if_free(self):
        """Take the turn for cleanup without waiting for a running attempt."""
        fd = self._claim()
        try:
            yield fd is not None
        finally:
            if fd is not None:
                self._free(fd)

    def _claim(self, flags=os.O_RDWR | os.O_CREAT) -> int | None:
        """None: another process has it, or is deleting the file, so try again."""
        if flags & os.O_CREAT:
            self.file.parent.mkdir(exist_ok=True)
        try:
            fd = os.open(self.file, flags, 0o600)
        except PermissionError:
            if sys.platform == "win32":
                return None
            raise
        try:
            if self._lock(fd) and (sys.platform == "win32" or self._has_its_name(fd)):
                return fd
        except BaseException:
            os.close(fd)
            raise
        os.close(fd)
        return None

    @staticmethod
    def _lock(fd) -> bool:
        try:
            _try_lock(fd)
        except (BlockingIOError, PermissionError):
            return False
        except OSError as error:
            # Windows is expected to say EINVAL on a drive without locks. Not tried on such a drive, but a
            # lock that somebody holds is EACCES.
            if error.errno not in NO_LOCKS and not (sys.platform == "win32" and error.errno == errno.EINVAL):
                raise
        return True

    def _has_its_name(self, fd) -> bool:
        """False: whoever had the lock before deleted the file, and the next one makes a new one."""
        try:
            return os.path.samestat(os.fstat(fd), os.stat(self.file))
        except FileNotFoundError:
            return False

    def _free(self, fd):
        """The file goes too, or offers with ever new ids would fill the disk. Windows deletes none that
        somebody has open, so it goes after the lock. Elsewhere it goes before: `_has_its_name`."""
        if sys.platform == "win32":
            with suppress(OSError):  # there was no lock
                _unlock(fd)
            os.close(fd)
        with suppress(OSError):
            self.file.unlink()
        if sys.platform != "win32":
            os.close(fd)  # the lock belongs to this open file, and goes with it


class Lock:
    """Held around each step that reads and changes records of one home, by one thread of one process.
    The system frees it if that process dies. One for the whole home: with one for each folder, two
    steps could wait for each other. The thread that has it may take it again."""

    def __init__(self, home: Path):
        self.file = home / "records.lock"
        self._thread, self._depth, self._fd = threading.RLock(), 0, -1

    def __enter__(self):
        self._thread.acquire()
        try:
            if not self._depth:
                self._fd = self._open()
            self._depth += 1
        except BaseException:
            self._thread.release()
            raise

    def __exit__(self, *_):
        try:
            self._depth -= 1
            if not self._depth:
                try:
                    _unlock(self._fd)
                finally:
                    os.close(self._fd)
        finally:
            self._thread.release()

    @contextmanager
    def where_supported(self):
        """For steps that can run on a drive without locks, with one process owning the store there.
        A busy lock or a failed drive still stops the step."""
        with ExitStack() as held:
            try:
                held.enter_context(self)
            except OSError as error:
                if error.errno not in NO_LOCKS:
                    raise
            yield

    def _open(self) -> int:
        self.file.parent.mkdir(0o700, parents=True, exist_ok=True)
        fd = os.open(self.file, os.O_RDWR | os.O_CREAT, 0o600)
        until = monotonic() + PATIENCE
        while True:
            try:
                _try_lock(fd)
                return fd
            except (BlockingIOError, PermissionError):  # another process has it
                if monotonic() >= until:
                    os.close(fd)
                    raise
            except BaseException:
                os.close(fd)
                raise
            sleep(0.001 + secrets.randbelow(4) / 1000)


_locks: dict[str, Lock] = {}  # by home: those of one process have to know of each other


def lock_of(home: Path) -> Lock:
    return _locks.setdefault(os.path.realpath(home), Lock(home))


def whole(step):
    """Makes `step`, a method of `Records`, one step for every task, thread and process. Nothing in it
    may wait for another task or call the app."""

    @wraps(step)
    def locked(self, *args, **kwargs):
        with self.lock:
            return step(self, *args, **kwargs)

    return locked


def patient(step):
    """Runs `step` again for a moment while another program has its file open, on Windows."""
    until = monotonic() + BRIEF
    while True:
        try:
            return step()
        except PermissionError:
            if not OPEN_FILES_STAY or monotonic() >= until:
                raise
        sleep(0.005)


class Records:
    """Small records of one home, a file each. Whoever changes one after reading it does so in a step
    that is `whole`."""

    kind: str  # the name of their folder

    def __init__(self, home: Path):
        self.folder = home / self.kind
        self.lock = lock_of(home)

    def _read(self, name) -> dict | None:
        if not self.folder.is_dir():
            return None
        # Also to read: Windows replaces no file that another process has open.
        with self.lock, suppress(FileNotFoundError):
            return json.loads((self.folder / f"{name}.json").read_text("utf-8"))
        return None

    @whole
    def _write(self, name, record):
        """On disk before it returns: what comes next relies on it."""
        self.folder.mkdir(parents=True, exist_ok=True)
        file = self.folder / f"{name}.json"
        temporary = file.with_suffix(f".{secrets.token_hex(8)}.tmp")
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
        with os.fdopen(os.open(temporary, flags, 0o600), "w", encoding="utf-8") as f:
            json.dump(record, f)
            f.flush()
            os.fsync(f.fileno())
        patient(lambda: os.replace(temporary, file))  # `Trust` also reads without the lock
        if os.name == "posix":
            folder = os.open(self.folder, os.O_RDONLY)
            try:
                os.fsync(folder)
            finally:
                os.close(folder)


class Codes(Records):
    """The codes that are open, and those that this peer tried."""

    kind = "codes"

    def _over(self, slot: int, record: dict) -> bool:
        """Whether the time of `record` is over. Its `w` goes then (rule 5)."""
        over = record["expires"] <= time.time()
        if over and record["password"]:
            self._write(f"slot-{slot}", record | {"password": None})
        return over

    def open(self, extension: str, lifetime: float, taken=frozenset(), ring=False) -> Code:
        """Makes a code for one meeting, that works for `lifetime` seconds but at most an hour.
        `taken` are the slots that others show on this network. A used or burnt code keeps its slot
        until its time is over, so that nobody who still has it meets a new one there. `ring` puts
        two random numbers before the slot, for a meeting across networks (§11.12).

        Experimental: the cryptography has had no outside review.
        """
        return self.open_with_expiry(extension, lifetime, taken, ring)[0]

    @whole
    def open_with_expiry(self, extension: str, lifetime: float, taken=frozenset(), ring=False) -> tuple[Code, float]:
        """Keep the expiry to close just this code, even if its slot is later reused."""
        records = {s: self._read(f"slot-{s}") for s in SLOTS}
        held = {s for s, record in records.items() if record and not self._over(s, record)}
        free = [s for s in SLOTS if s not in taken and s not in held]
        if not free:
            raise ValueError("every slot for a code is taken; wait until one runs out")
        slot = secrets.choice(free)
        locator = "-".join(map(str, (secrets.choice(SLOTS), secrets.choice(SLOTS), slot)))
        text = "-".join([locator if ring else str(slot), *(secrets.choice(WORDS) for _ in range(3))])
        code = Code(slot, text, locator if ring else None)
        w = pake.password(extension, code.text)
        expires = time.time() + min(lifetime, LONGEST)
        self._write(f"slot-{slot}", {
            "extension": extension, "password": w.hex(), "guesses": 0, "redeemed": False,
            "expires": expires,
        })  # fmt: skip
        return code, expires

    @whole
    def admit(self, slot: int) -> Admitted | None:
        """Counts a guess, durably, before anything of the exchange happens."""
        record = self._read(f"slot-{slot}")
        if not record or self._over(slot, record) or record["redeemed"]:
            return None
        if record["guesses"] >= GUESSES or not record["password"]:
            return None
        w = bytes.fromhex(record["password"])
        record["guesses"] += 1
        if record["guesses"] == GUESSES:
            record["password"] = None
        self._write(f"slot-{slot}", record)
        return Admitted(slot, record["expires"], record["extension"], w)

    def redeem(self, admitted: Admitted) -> bool:
        """Uses the code up, durably. False if its time is over, or if another peer was faster."""
        return self.close(admitted.slot, admitted.expires)

    @whole
    def close(self, slot: int, expires: float) -> bool:
        record = self._read(f"slot-{slot}")
        if not record or self._over(slot, record):
            return False
        if record["redeemed"] or record["expires"] != expires:
            return False
        self._write(f"slot-{slot}", record | {"redeemed": True, "password": None})
        return True

    @staticmethod
    def _tried(w: bytes) -> str:
        return f"tried-{blake3(w).hexdigest()[:32]}"

    @whole
    def may_try(self, w: bytes) -> bool:
        """The joiner's side: counts a guess with this code, durably, before its share is sent.
        Each exchange gives whoever answers one guess at the code, so this is limited too."""
        now = time.time()
        for file in self.folder.glob("tried-*.json"):
            if json.loads(file.read_text("utf-8"))["since"] + REMEMBER <= now:
                file.unlink()
        record = self._read(self._tried(w)) or {"since": now, "guesses": 0}
        if record["guesses"] >= GUESSES:
            return False
        self._write(self._tried(w), record | {"guesses": record["guesses"] + 1})
        return True

    def tried_enough(self, w: bytes):
        """The code did its work, and is never tried again."""
        self._write(self._tried(w), {"since": time.time(), "guesses": GUESSES})
