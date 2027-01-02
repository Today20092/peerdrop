"""The peers that a person paired with (§11.3), and those they unpaired. A record says who a peer is.
It gives access to nothing: folders have their tokens, and an offer still asks the person.

Receive grants (extensions/receive-grants.md) are kept here too: a person lets one paired peer leave
files in one folder without a question. An experiment that nobody has reviewed, and off by default.
"""

import asyncio
import ctypes
import json
import os
import secrets
import stat
import sys
import time
from collections.abc import Callable
from contextlib import suppress
from dataclasses import dataclass, replace
from pathlib import Path
from typing import ClassVar

from .. import rules
from . import code
from .code import Records, _try_lock, _unlock, whole
from .holding import Holding
from .identity import _shown, fingerprint
from .link import Link
from .room import Room


class KeyChanged(ValueError):
    """Another key than the one that was paired has this name. Nothing was paired: a person has to
    check which one is right. `other` is the record of the paired one."""

    def __init__(self, other: dict):
        super().__init__(f"{other['label']} is paired with another key")
        self.other = other


class Trust(Records):
    """The records of one home, each with `peer`, `label`, `trust` (`paired` or `revoked`),
    `paired`, `revoked` (both times) and `addrs`.

    shortcut: `addrs` stay those of the pairing, and this peer has no lookup; pair again when a
    device moved.
    """

    kind = "peers"

    def __init__(self, home):
        super().__init__(home)
        self.room = Room(home)  # the only one of this home: it knows what is being written now
        self.room.trust = self
        self.grants = Grants(home, self)

    def peers(self) -> list[dict]:
        """Every peer that was paired once, also those unpaired since."""
        # A record removed since the glob is left out.
        return [r for file in self.folder.glob("*.json") if (r := self._read(file.stem))]

    def peer(self, id: str) -> dict | None:
        return self._read(id)

    def _seen(self, id: str) -> dict | None:
        """One record as it is now, also while another program keeps the lock. That is enough to look:
        `_write` puts a whole record in place in one step. Whoever decides with other records, or writes,
        holds the lock around all of it. None: there is no record. One that cannot be read raises."""

        def read():
            try:
                found = json.loads((self.folder / f"{id}.json").read_text("utf-8"))
            except FileNotFoundError:
                return None
            _check(isinstance(found, dict) and found.get("peer") == id)
            _check(type(found.get("paired")) in (int, float))
            if found.get("trust") == "paired":
                _check("revoked" in found and found["revoked"] is None)
            else:
                _check(found.get("trust") == "revoked" and type(found.get("revoked")) in (int, float))
            return found

        if code.OPEN_FILES_STAY and self.folder.is_dir():  # take turns with a writer if possible
            with suppress(BlockingIOError, PermissionError), self.lock.where_supported():
                return read()
        return code.patient(read)

    def paired(self, id: str) -> dict | None:
        record = self._seen(id)
        return record if record and record["trust"] == "paired" else None

    def revoked(self, id: str) -> bool:
        record = self._seen(id)
        return bool(record) and record["trust"] == "revoked"

    def link(self, id: str) -> Link:
        """Where a paired peer was last. Dialling it reaches this key or nobody."""
        if not (record := self.paired(id)):
            raise ValueError("that peer is not paired")
        return Link(id, "push", [], record["addrs"], None)

    def key_changed(self, name: str, id: str) -> dict | None:
        """The paired peer that has this name while `id` is another key: somebody pretends, or the
        device was set up anew. Warn the person. It never becomes trusted on its own."""
        same = (r for r in self.peers() if r["label"].lower() == name.lower() and r["peer"] != id)
        return next((r for r in same if r["trust"] == "paired"), None)

    @whole
    def unpair(self, id: str) -> bool:
        """Ends the trust at once, on this side only. The record stays, so that this peer is kept
        out also where a stranger may ask. False if it was not paired. Permissions that depend on
        that trust end first (its receive grant, and §11.11), so that a crash leaves none of a peer that
        is out, and the room that this peer reserved for it is free. If that fails, the trust ends all the same, and then the error comes."""
        try:
            try:
                self.grants.revoke(id)
            finally:
                try:
                    Holding(self.folder.parent).end_trust(id)
                finally:
                    self.room.free(id)
        finally:
            if record := self.paired(id):
                self._write(id, record | {"trust": "revoked", "revoked": time.time()})
        if record:
            self.room.trim_ended()
        return bool(record)

    @whole
    def pin(self, id: str, addrs, claims: str, label=None, replace=None) -> dict:
        """Trusts a peer. `replace`: the id of the paired peer that the person was shown as the one
        with this name, and agreed to replace. It is unpaired, and no other ever is."""
        known = self.paired(id) or {"label": ""}
        label = _shown(label or "") or known["label"] or _shown(claims) or fingerprint(id)
        if other := self.key_changed(label, id):
            if replace != other["peer"]:
                raise KeyChanged(other)
            # First, so that a crash leaves nobody trusted rather than both.
            self.unpair(other["peer"])
        record = {"peer": id, "label": label, "trust": "paired", "paired": time.time(),
                  "revoked": None, "addrs": list(addrs)}  # fmt: skip
        self._write(id, record)
        return record

    def stands(self, record: dict | None) -> bool:
        """Whether the peer of `record` is still paired by that same yes. Nothing ends a None."""
        return not record or (self.paired(record["peer"]) or {}).get("paired") == record["paired"]

    async def unpaired(self, record: dict | None):
        """Returns once `record` stands no more. It looks once a second, so ask `stands` as well
        where an answer comes in."""
        while self.stands(record):
            await asyncio.sleep(1)


# --- Receive grants: the letters are those of the rules in extensions/receive-grants.md ---

DAY = 24 * 60 * 60 * 1000
GB = 1_000_000_000
LIMITS = {"files": 500, "file_size": 10 * GB, "daily_deliveries": 20, "daily_bytes": 20 * GB, "at_once": 4}
GRANT_ROUTES = ("local", "anywhere")
SETTINGS = {"v": 1, "paused": False, "must_stay_free": 10 * GB}
FIELDS = {"v", "paired", "made_ms", *LIMITS, "id", "ends", "ended", "revoked", "routes", "folder"}
UNKNOWN_ROOM = 2**64  # what `peer.free_space` says when the system does not tell
FAR = 1 << 30  # where a run is locked: Windows lets nobody read a byte that is locked
UNREADABLE = OSError, ValueError, KeyError, TypeError, AttributeError


def _now() -> int:
    return time.time_ns() // 1_000_000


def _check(ok):
    if not ok:
        raise ValueError("not a record that this program knows")


def _count(value) -> bool:
    return type(value) is int and value >= 0


def _record(found, fields) -> dict:
    _check(isinstance(found, dict) and found.keys() == fields and _count(found["v"]) and found["v"] == 1)
    return found


def _born(fd: int) -> int | float | None:
    """When an open folder was made. Python before 3.15 has no `statx` for Linux."""
    if not sys.platform.startswith("linux"):
        found = os.fstat(fd)
        return getattr(found, "st_birthtime_ns", None) or getattr(found, "st_birthtime", None)
    statx = getattr(ctypes.CDLL(None, use_errno=True), "statx", None)
    if not statx:
        return None
    out = ctypes.create_string_buffer(256)
    statx.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_uint, ctypes.c_char_p]
    if statx(fd, b"", 0x1000, 0x800, out):  # AT_EMPTY_PATH, STATX_BTIME
        return None
    if not int.from_bytes(out.raw[:4], sys.byteorder) & 0x800:
        return None
    seconds = int.from_bytes(out.raw[80:88], sys.byteorder, signed=True)
    return seconds * 1_000_000_000 + int.from_bytes(out.raw[88:92], sys.byteorder)


def _open_folder(path: Path) -> int:
    """Opens a folder that exists, and follows no link at its end."""
    if sys.platform != "win32":
        return os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    import msvcrt

    create = ctypes.WinDLL("kernel32", use_last_error=True).CreateFileW
    create.restype = ctypes.c_void_p
    number, pointer = ctypes.c_ulong, ctypes.c_void_p
    create.argtypes = [ctypes.c_wchar_p, number, number, pointer, number, number, pointer]
    # To list it, shared to read and write but not to delete: nobody can move it while it is open.
    # OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT.
    handle = create(str(path), 0x81, 3, None, 3, 0x02200000, None)
    if handle == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    fd = msvcrt.open_osfhandle(handle, os.O_RDONLY)
    found = os.fstat(fd)
    if not stat.S_ISDIR(found.st_mode) or found.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        os.close(fd)
        raise OSError("a link, or no folder")
    return fd


class Folder:
    """A folder that is held open (G7). `path` is where it is, and `root` a path that leads to this
    opened folder also when another one takes its place. `kept` is what a grant keeps of it."""

    def __init__(self, path: Path):
        self.fd = _open_folder(path)
        try:
            found = os.fstat(self.fd)
            self.path = path.resolve(strict=True)
            self.root = self.path  # on Windows, as nobody can move it now
            if sys.platform.startswith("linux"):
                self.root = Path(f"/proc/self/fd/{self.fd}")
            elif sys.platform == "darwin":
                self.root = Path(f"/.vol/{found.st_dev}/{found.st_ino}")
            for way in (self.path, self.root):
                if not os.path.samestat(way.stat(), found):
                    raise OSError("the folder was replaced")
            if not found.st_ino or not (born := _born(self.fd)):
                raise OSError("this system does not say which folder it is")
            self.drive = found.st_dev
            self.kept = {"path": str(self.path), "number": found.st_ino, "born": born}
        except BaseException:
            self.close()
            raise

    def close(self):
        os.close(self.fd)


class SettingsLost(ValueError):
    """There are grants, and the settings for all of them are missing or cannot be read. Nothing was
    written."""

    def __init__(self):
        super().__init__("the settings of all grants are lost: pause all grants, or turn them on, to store them anew")


def _account_home() -> str | None:
    """The home folder of this account, whatever the environment says."""
    if sys.platform != "win32":
        import pwd

        with suppress(KeyError):
            return pwd.getpwuid(os.getuid()).pw_dir
        return None
    path = ctypes.create_unicode_buffer(260)
    ask = ctypes.windll.shell32.SHGetFolderPathW
    return path.value if ask(None, 0x28, None, 0, path) == 0 else None  # CSIDL_PROFILE


def _homes() -> list[Path]:
    """The home folders that exist: the one from the environment, and the one of the account."""
    told = os.environ.get("USERPROFILE" if os.name == "nt" else "HOME"), _account_home()
    return [Path(home).resolve() for home in told if home and Path(home).is_absolute() and Path(home).is_dir()]


def refused(folder: Path, states) -> bool:
    """Whether new files in this resolved folder could change how the computer behaves (G7). `states`:
    the folders where PeerDrop and the app keep their state. It goes by the folders and not by the
    text of their paths."""

    def above(low: Path, high: Path) -> bool:
        """Whether `high` is `low` or one of its parents."""
        return any(os.path.samefile(at, high) for at in (low, *low.parents))

    homes = _homes()
    if not homes or any(above(home, folder) for home in homes):
        return True
    if folder == folder.parent or folder.stat().st_dev != folder.parent.stat().st_dev:
        return True
    for state in states:
        state = Path(state).resolve(strict=True)
        if above(state, folder) or above(folder, state):
            return True
    system = {"darwin": "library", "win32": "appdata"}.get(sys.platform)
    for at in folder.parents:
        if any(os.path.samefile(at, home) for home in homes):
            below = folder.relative_to(at).parts
            if any(name.startswith(".") for name in below) or below[0].lower() == system:
                return True
    return False


@dataclass
class Asked:
    """An offer as a grant looks at it. `items`: all of it, as they would be applied. `needed`: the bytes
    of every item, and of temporary files. `whole`: whether the receiver can take every item. `every`:
    whether it names every item of its delivery. `by`: who accepted
    this delivery before, "nobody", "grant" or "person". `local`: whether a local path is open now.
    `free` tells the room on the drive of a folder, and `writing` what this whole process may
    still write on a drive."""

    delivery: str
    items: list[dict]
    needed: int
    whole: bool
    every: bool
    by: str
    local: bool
    free: Callable[[Path], float]
    writing: Callable[[int], int]


class Running:
    """A delivery that a grant accepted. Its file is locked while it runs, and the system frees that
    after a crash (G5)."""

    def __init__(self, grants: "Grants", peer: str, grant: dict, folder: Folder, asked: Asked):
        self.grants, self.peer, self.grant, self.folder = grants, peer, grant, folder
        self.asked, self.use = asked, None
        self.sent = False  # whether `accept` may have left: then the use stays
        self.counted = False  # whether `Asked.writing` knows of it
        self.file = grants.folder / f"run-{secrets.token_hex(8)}"
        about = {"peer": peer, "delivery": asked.delivery, "bytes": asked.needed, "drive": folder.drive}
        self.fd = os.open(self.file, os.O_RDWR | os.O_CREAT | os.O_EXCL, 0o600)
        try:
            os.write(self.fd, json.dumps(about).encode())
            os.lseek(self.fd, FAR, os.SEEK_SET)
            _try_lock(self.fd)
        except BaseException:
            os.close(self.fd)
            raise
        grants.own[self.file.name] = self

    def gone(self) -> str | None:
        """Why the grant does not stand any more (G6), in a word of G3."""
        return self.grants.gone(self)

    def release(self):
        """It is over. If no `accept` was sent, its use is given back."""
        try:
            if self.use and not self.sent:
                with suppress(*UNREADABLE):  # then it stays counted: one too many, never one too few
                    self.grants.give_back(self.peer, self.use)
        finally:
            self.folder.close()
            self.grants.own.pop(self.file.name, None)
            with suppress(OSError):
                _unlock(self.fd)
            os.close(self.fd)
            with suppress(OSError):  # somebody looks at it, and removes it
                self.file.unlink()


class Grants(Records):
    """The receive grants of one home. Each is two records, as counting must never bring a revoked
    grant back: `grant-PEER`, and `uses-PEER`, which outlives it. `settings` holds for all of them."""

    kind = "grants"
    own: ClassVar[dict[str, Running]] = {}  # what runs in this process, in every home

    def __init__(self, home, trust: Trust):
        super().__init__(home)
        self.trust = trust
        self.states = [home]  # an app adds its own state folder (G7)

    # What the person does. Only this makes, changes or ends a grant.

    @whole
    def make(self, peer: str, folder, ends, *, routes="local", **limits) -> dict:
        """Lets a paired peer leave files in an existing folder, replacing any previous grant.
        Use "anywhere" only after the person sees the warnings in G8 and agrees. `ends`: a time
        in ms, or "never". `limits`: those of `LIMITS` that the person changed."""
        now = _now()
        if not (pairing := self.trust.paired(peer)):
            raise ValueError("that peer is not paired")
        if ends != "never" and not (_count(ends) and ends > now):
            raise ValueError("a grant ends at a later time, or never")
        if routes not in GRANT_ROUTES:
            raise ValueError("a grant takes local or anywhere")
        if limits.keys() - LIMITS.keys() or not all(_count(n) and n for n in limits.values()):
            raise ValueError("not a limit of a grant")
        settings = self._settings_or_lost()
        self._locks_out()
        opened = Folder(Path(folder).resolve(strict=True))
        try:
            if refused(opened.path, self.states):
                raise ValueError("no grant can be given for this folder")
        finally:
            opened.close()
        self._write("settings", settings)  # before the grant: without them it covers nothing
        # Uses belong to the peer and stay. Times from a clock that was wrong are moved to now (G5).
        uses: dict = {"v": 1, "last_use_ms": 0, "uses": []}
        if self._read(f"uses-{peer}") is not None:
            uses = self._uses(peer)
        moved = [use | {"at_ms": min(use["at_ms"], now)} for use in uses["uses"]]
        self._write(f"uses-{peer}", uses | {"last_use_ms": min(uses["last_use_ms"], now), "uses": moved})
        grant = {
            "v": 1, "id": secrets.token_hex(8), "paired": pairing["paired"], "made_ms": now,
            "ends": ends, "ended": False, "revoked": False, "routes": routes, "folder": opened.kept,
            **LIMITS, **limits,
        }  # fmt: skip
        self._write(f"grant-{peer}", grant)
        return grant

    @whole
    def revoke(self, peer: str):
        """Ends the grant of a peer for good. It stays stored as revoked."""
        if grant := self._read(f"grant-{peer}"):
            self._write(f"grant-{peer}", grant | {"revoked": True})

    @whole
    def set(self, *, must_stay_free: int):
        """The bytes that stay free on a drive."""
        if not _count(must_stay_free):
            raise ValueError("not a number of bytes")
        self._write("settings", self._settings_or_lost() | {"must_stay_free": must_stay_free})

    @whole
    def pause(self, paused: bool = True, *, lost=False):
        """Stops all grants until the person turns them on again. This alone stores settings that were
        lost anew. To turn grants on then needs `lost`: first tell the person that a pause from before
        is lost, and that every grant will count."""
        if type(paused) is not bool or type(lost) is not bool:
            raise ValueError("pause and lost must be flags")
        try:
            settings = self._settings_or_lost()
        except SettingsLost:
            if not paused and not lost:
                raise
            settings = SETTINGS
        self._write("settings", settings | {"paused": paused})

    # What is stored. A record that is missing, or that this program does not know, raises.

    @staticmethod
    def _known_settings(found) -> dict:
        _record(found, SETTINGS.keys())
        _check(type(found["paused"]) is bool and _count(found["must_stay_free"]))
        return found

    def _settings(self) -> dict:
        return self._known_settings(self._read("settings"))

    def _settings_or_lost(self) -> dict:
        """The settings, or those of the start while there never was a grant."""
        try:
            if (settings := self._read("settings")) is not None:
                return self._known_settings(settings)
            # glob hides errors reading the directory. Only a first start gets defaults.
            if not any(file.match("grant-*.json") for file in self.folder.iterdir()):
                return SETTINGS
        except FileNotFoundError:
            return SETTINGS  # no grants folder yet
        except UNREADABLE:
            pass
        raise SettingsLost

    def _uses(self, peer) -> dict:
        found = _record(self._read(f"uses-{peer}"), {"v", "last_use_ms", "uses"})
        _check(_count(found["last_use_ms"]) and isinstance(found["uses"], list))
        for use in found["uses"]:
            _check(use.keys() == {"delivery", "at_ms", "bytes", "every"})
            _check(isinstance(use["delivery"], str) and use["delivery"])
            _check(_count(use["at_ms"]) and _count(use["bytes"]) and type(use["every"]) is bool)
        return found

    def _grant(self, peer) -> dict | None:
        found = self._read(f"grant-{peer}")
        if found is None:
            return None
        found = _record(found, FIELDS)
        _check(isinstance(found["id"], str) and found["id"] and found["routes"] in GRANT_ROUTES)
        _check(type(found["paired"]) in (int, float) and _count(found["made_ms"]))
        _check(all(_count(found[name]) and found[name] for name in LIMITS))
        _check(type(found["ended"]) is bool and type(found["revoked"]) is bool)
        _check(found["ends"] == "never" or _count(found["ends"]))
        folder = found["folder"]
        _check(folder.keys() == {"path", "number", "born"} and Path(folder["path"]).is_absolute())
        _check(_count(folder["number"]) and type(folder["born"]) in (int, float))
        return found

    def _note_end(self, peer, grant, now):
        """Stores that an end has passed, so that no clock undoes it (G5)."""
        if not grant["ended"] and grant["ends"] != "never" and grant["ends"] <= now:
            grant["ended"] = True
            self._write(f"grant-{peer}", grant)

    def _locks_out(self):
        """Raises on a drive that says "locked" although nothing is. Call it with the lock."""
        fd = os.open(self.lock.file, os.O_RDWR)
        try:
            _try_lock(fd)
        except (BlockingIOError, PermissionError):
            return
        finally:
            os.close(fd)
        raise OSError("this drive has no lock between processes")

    def _running(self) -> dict[str, dict]:
        """What runs under a grant, in every process. What a crash left is removed."""
        found = {}
        for file in self.folder.iterdir():
            if not file.name.startswith("run-"):
                continue
            if file.name in self.own:
                about = file.read_bytes()
            else:
                try:
                    fd = os.open(file, os.O_RDWR)
                except FileNotFoundError:
                    continue  # it ended just now
                try:
                    about = os.read(fd, 4096)
                    os.lseek(fd, FAR, os.SEEK_SET)
                    try:
                        _try_lock(fd)
                    except (BlockingIOError, PermissionError):
                        pass
                    else:
                        _unlock(fd)
                        about = None
                finally:
                    os.close(fd)
            if about is None:
                with suppress(OSError):
                    file.unlink()
            else:
                found[file.name] = json.loads(about)
        return found

    # What a grant decides.

    def _stands(self, peer, grant, settings, now) -> str | None:
        """The first word of G3 that holds also for what runs. Everything was read by then."""
        pairing = self.trust.paired(peer)
        self._note_end(peer, grant, now)
        if settings["paused"]:
            return "paused"
        if grant["revoked"]:
            return "revoked"
        if not pairing or pairing["paired"] != grant["paired"]:
            return "pairing_ended"
        return "ended" if grant["ended"] else None

    def _room(self, asked, folder, running, settings, besides) -> bool:
        """Whether enough room stays, without what `besides` holds already."""
        room = asked.free(folder.root)
        here = [run for run in self.own.values() if run.folder.drive == folder.drive and not run.counted]
        others = (run for name, run in running.items() if run["drive"] == folder.drive and name not in self.own)
        still = asked.writing(folder.drive) + sum(run.asked.needed for run in here if run is not besides)
        still += sum(run["bytes"] for run in others)
        return room < UNKNOWN_ROOM and room - still - asked.needed >= settings["must_stay_free"]

    def gone(self, run: Running) -> str | None:
        try:
            with self.lock:
                grant, settings = self._grant(run.peer), self._settings()
                _check(grant)
                assert grant
                if why := self._stands(run.peer, grant, settings, _now()):
                    return why
                if grant["id"] != run.grant["id"]:
                    return "revoked"
                return None
        except UNREADABLE:
            return "unreadable"

    def again(self, run: Running, local: bool) -> str | None:
        """The whole check once more, just before `accept` (G6). A word of G3, if it does not hold now."""
        try:
            with self.lock:
                found = self._look(run.peer, replace(run.asked, local=local), _now(), run)
                if found is None or isinstance(found, str):
                    return found or "revoked"
                grant, *_, folder = found
                folder.close()
                return "revoked" if grant["id"] != run.grant["id"] else None
        except UNREADABLE:
            return "unreadable"

    def take(self, peer: str, asked: Asked) -> Running | str | None:
        """Accepts an offer under the grant of a paired peer, and counts that, in one step between all
        processes. Or says in a word of G3 why the person is asked. None: there is no grant."""
        try:
            with self.lock:
                return self._take(peer, asked)
        except UNREADABLE:
            return "unreadable"

    def _take(self, peer, asked) -> Running | str | None:
        now = _now()
        found = self._look(peer, asked, now)
        if found is None or isinstance(found, str):
            return found
        grant, uses, counting, free, folder = found
        run = None
        try:
            run = Running(self, peer, grant, folder, asked)
            if not free:
                size = sum(item["size"] for item in asked.items)
                use = {"delivery": asked.delivery, "at_ms": now, "bytes": size, "every": asked.every}
                self._write(f"uses-{peer}", uses | {"last_use_ms": now, "uses": [*counting, use]})
                run.use = use
            return run
        except BaseException:
            (run.release if run else folder.close)()
            raise

    def _look(self, peer, asked, now, run: Running | None = None) -> tuple | str | None:
        """Goes through the rows of G3. What `run` took already does not count against itself."""
        grant = self._grant(peer)
        if not grant or not self.trust.paired(peer):
            return None
        self._locks_out()
        settings, uses, running = self._settings(), self._uses(peer), self._running()
        if run:
            running.pop(run.file.name, None)
            uses = self._without(uses, run.use)
        if why := self._stands(peer, grant, settings, now):
            return why
        if now < max(grant["made_ms"], uses["last_use_ms"]):
            return "clock"
        if asked.by == "person":
            return "asked_before"
        # `false` means the same as leaving it out (§11.4).
        applied = (i.get("x-exec") or "x-text-intent" in i for i in asked.items)
        plain = (i["kind"] == "file" and "size" in i for i in asked.items)
        if not asked.whole or any(applied) or not all(plain):
            return "content"
        if len(asked.items) > grant["files"]:
            return "files"
        if any(item["size"] > grant["file_size"] for item in asked.items):
            return "file_size"
        counting = [use for use in uses["uses"] if use["at_ms"] > now - DAY]
        size = sum(item["size"] for item in asked.items)
        # A use that counted only some items of the delivery makes no later retry free (G4).
        free = asked.by == "grant" and any(u["delivery"] == asked.delivery and u["every"] for u in counting)
        free = free or bool(run and not run.use)
        if not free and len(counting) >= grant["daily_deliveries"]:
            return "daily_deliveries"
        if not free and sum(use["bytes"] for use in counting) + size > grant["daily_bytes"]:
            return "daily_bytes"
        deliveries = [other["delivery"] for other in running.values() if other["peer"] == peer]
        if len(deliveries) >= grant["at_once"] or asked.delivery in deliveries:
            return "at_once"
        if not (folder := self._folder(grant["folder"], asked.items)):
            return "folder"
        why: str | None = "free_space"
        try:
            if self._room(asked, folder, running, settings, run):
                why = None if asked.local or grant["routes"] == "anywhere" else "not_local"
        finally:
            if why:
                folder.close()
        return why or (grant, uses, counting, free, folder)

    def _folder(self, kept, items) -> Folder | None:
        """The folder of a grant, opened, if it is still the same and no grant refuses it (G7)."""
        try:
            folder = Folder(Path(kept["path"]))
        except (OSError, RuntimeError):
            return None
        try:
            same = all(folder.kept[key] == kept[key] for key in ("number", "born"))
            long = os.name == "nt" and any(rules.too_long(str(folder.path), i["path"]) for i in items)
            if same and not long and not refused(folder.path, self.states):
                return folder
        except (OSError, RuntimeError):
            pass
        folder.close()
        return None

    @whole
    def give_back(self, peer: str, use: dict):
        """Takes back what `take` counted."""
        self._write(f"uses-{peer}", self._without(self._uses(peer), use))

    @staticmethod
    def _without(uses: dict, use: dict | None) -> dict:
        """Without one use. Its time may have been moved since."""
        same = [n for n, u in enumerate(uses["uses"]) if use and u | {"at_ms": use["at_ms"]} == use]
        return uses | {"uses": [u for n, u in enumerate(uses["uses"]) if n not in same[-1:]]}
