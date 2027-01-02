"""Asking a holder for room (§11.11): `reserve`, `status` and `stop` of `x-peerdrop-hold`, and what the
holder and the sender keep.

An experiment, off unless a person turns it on. Only a separate marked offer carries a file.
"""

import asyncio
import ipaddress
import secrets
import time
from collections import Counter
from pathlib import Path
from contextlib import contextmanager, suppress
from typing import NamedTuple

from . import hold, seal
from .code import Records, claim, release, whole
from .frames import Malformed
from .holding import DAY, HOUR, KEPT, TYPE, Holding, now_ms
from .pause import Stop, Stops

OPS = ("reserve", "status", "stop", "commit")
LASTS = 900_000  # a reservation without an upload: 15 minutes
LONGEST = 30 * DAY  # from a reservation to its deadline
ANSWER = 10  # seconds that the app has
LOOK = 60_000  # the most idle time that one look adds: what is more, this process slept
STANDBY = 60  # seconds after the last renewal in which a copy is not presented
QUESTIONS = 8  # to the app about strangers at one time
REQUESTS = 60  # of strangers from one address in an hour
ADDRESSES = 1024  # whose requests are counted, and the same for the bytes of a day
RELAYED = "relayed"  # the one address of everyone who comes over a relay or from an unknown one


class Limits(NamedTuple):
    """How the senders that the person does not know share their part. None: no limit of its own. `unknown`:
    all who come over a relay or from an unknown address, together. The `placements` in all are also at most
    half of the total."""

    placements: int = 8
    sender_placements: int = 1
    sender_bytes: int | None = None
    address_placements: int = 2
    address_bytes: int | None = None
    address_bytes_per_day: int | None = None
    unknown_placements: int = 2
    unknown_bytes: int | None = None
    unknown_bytes_per_day: int | None = None
    spread_when_half_full: bool = False


class Totals(NamedTuple):
    """What a holder takes from all senders together. `strangers_bytes`: the part of it for senders that
    the person does not know, all of them together. None takes no such sender: a switch of its own."""

    bytes: int
    placements: int
    strangers_bytes: int | None = None
    strangers: Limits = Limits()

    @classmethod
    def of(cls, record: dict) -> "Totals":
        rest = {k: v for k, v in record.items() if k != "strangers"}
        return cls(**rest, strangers=Limits(**record.get("strangers", {})))


class Answer(NamedTuple):
    """What the app says to a request: `yes`, `full` or `denied`, and for a yes an earlier deadline."""

    word: str
    expires_at_ms: int | None = None


class Request(NamedTuple):
    """What the app is asked. The two pairs are placements and bytes that are taken now."""

    sender: str
    known: bool
    recipient: str
    any_holder: bool
    sealed_bytes: int
    expires_at_ms: int
    all: tuple[int, int]
    of_sender: tuple[int, int]


def address_of(conn) -> str:
    """Where the path in use comes from: an IPv6 one by its first 64 bits."""
    # Only iroh has several paths, and says which one is in use.
    path = next((p for p in conn.paths() if getattr(p, "is_selected", True)), None)
    if path is None or not path.is_ip:
        return RELAYED
    return address_in(path.remote_addr)


def address_in(addr: str) -> str:
    """The address in `ip:port`, as strangers are counted: an IPv6 one by its first 64 bits."""
    with suppress(ValueError):
        ip = ipaddress.ip_address(addr.rpartition(":")[0].strip("[]").partition("%")[0])
        ip = getattr(ip, "ipv4_mapped", None) or ip
        return str(ip) if ip.version == 4 else str(ipaddress.ip_network((ip, 64), strict=False))
    return RELAYED


def _network(address: str) -> str:
    """The network of an address that `address_in` gave: 24 bits of an IPv4 one, 48 of an IPv6 one."""
    if address == RELAYED:
        return address
    ip = ipaddress.ip_network(address).network_address
    return str(ipaddress.ip_network((ip, 24 if ip.version == 4 else 48), strict=False))


def _taken(placed) -> tuple[int, int]:
    return len(placed), sum(p["sealed_bytes"] for p in placed)


def _key(p):
    return p["sender"], p["hold_id"]


def _uncertain(p, permission, now):
    return not now or max(p["made_ms"], permission.signed_ms) > now + hold.MAX_AHEAD_MS


def _seen(p) -> tuple[int, int]:
    """Changes with new bytes and with counted idle time, in any process."""
    return p["idle"], p.get("synced_bytes", 0)


def _lasts(placed: dict, now) -> bool:
    """Not one that would last longer than any can: then the clock was set back."""
    return now < placed["reserve_until_ms"] <= now + LASTS


def _over(request, ended) -> dict:
    """The reply about a placement that is over: a result that the recipient signed says how."""
    if "result" in ended:
        return _reply(request, "ended") | {"result": ended["result"]}
    return _reply(request, ended["deleting"])


def _echoes(request, reply) -> bool:
    """Whether it is a reply to this request at all."""
    return bool(reply) and all(reply.get(k) == request[k] for k in ("op", "hold_id", "sender"))


def _reply(request, state, placed=None) -> dict:
    if placed and "file" in placed:
        state = "partial" if "evidence" not in placed else "standby" if "standby" in placed else "held"
        reply = _reply(request, state)
        reply.update(upload_id=placed["request"]["upload_id"], expires_at_ms=placed["expires_at_ms"])
        reply |= {"standby": True} if state == "partial" else {"sealed_blake3": placed["digest"]}
        return reply
    # With a placement it is `reserved`, and says that this holder can keep a copy on standby.
    times = {k: placed[k] for k in ("reserve_until_ms", "expires_at_ms")} | {"standby": True} if placed else {}
    return {"type": TYPE, **{k: request[k] for k in ("op", "hold_id", "sender")}, "state": state, **times}


def check(request: dict):
    """Malformed if a field is missing that this `op` needs."""
    needed = ["hold_id", "sender"]
    if request["op"] == "reserve":
        needed += ["recipient", "upload_id", "sealed_bytes", "expires_at_ms", "permission"]
    if request["op"] == "commit":
        needed += ["upload_id", "proof", "sealed_blake3", "envelope", "standby"]
    if request["op"] == "present":
        needed += ["pickup_id", "permission", "proof", "envelope"]
    if missing := [name for name in needed if name not in request]:
        raise Malformed(f"no {missing[0]}")


class PerAddress:
    """Counts the requests of strangers. In a table of fixed size, which forgets the oldest."""

    def __init__(self):
        self.hours = {}  # address -> [when its hour started, requests since]

    def may_ask(self, address, now) -> bool:
        """Counts one request from `address`."""
        hour = self.hours.get(address)
        if not hour or not hour[0] <= now < hour[0] + HOUR:
            self.hours.pop(address, None)
            if len(self.hours) >= ADDRESSES:
                del self.hours[min(self.hours, key=lambda a: self.hours[a][0])]
            hour = self.hours[address] = [now, 0]
        hour[1] += 1
        return hour[1] <= REQUESTS


class PerDay:
    """The bytes that each address reserved in its day. A table of fixed size too. It forgets a day that is
    over first, and then the address with the fewest bytes. Never RELAYED."""

    def __init__(self):
        self.days = {}  # address -> [when its day started, bytes since]

    @staticmethod
    def _runs(day, now) -> bool:
        return day[0] <= now < day[0] + DAY

    def used(self, belongs, now) -> int:
        """The bytes of every address that `belongs`."""
        return sum(day[1] for address, day in self.days.items() if self._runs(day, now) and belongs(address))

    def charge(self, address, size, now):
        day = self.days.get(address)
        if not day or not self._runs(day, now):
            self.days.pop(address, None)
            if len(self.days) >= ADDRESSES:
                others = self.days.keys() - {RELAYED}  # one address must not clear what all of those used
                del self.days[min(others, key=lambda a: (self._runs(self.days[a], now), self.days[a][1]))]
            day = self.days[address] = [now, 0]
        day[1] += size


class Room(Records):
    """What this peer holds for others. `room`: the totals and every placement, in one file, so that
    counting and reserving are one stored step."""

    kind = "holding"

    def __init__(self, home):
        super().__init__(home)
        self.trust = None  # a `Trust`: whom the person knows. It sets it.
        self._from = {}  # (sender, hold_id) -> the address, while this process runs
        self._requests = PerAddress()
        self._day = PerDay()
        self._asking = set()  # the unknown senders about which the app is asked now

        self._ended = []
        self._writing = set()
        self._delivering: dict[str, Stops] = {}  # file name -> what stops its pick-up
        self._renewed = {}  # file name -> when its standby was renewed, or this process first saw it
        self._idle = {}  # file name -> when this process last counted idle time, and what was stored then
        self.rates = {}
        self._turns = {}

    def path(self, p) -> Path:
        name = p["file"]
        if len(name) != 32 or any(c not in "0123456789abcdef" for c in name):
            raise ValueError("bad private file name")
        return self.folder / f"{name}.sealed"

    def _claim(self, p) -> int | None:
        """The lock of one upload between processes, or None if one of them writes it. Hold `lock`, and ask only
        for a placement that is there: the name of its file is never used again, so its lock can go with it."""
        return claim(self.path(p).with_suffix(".lock"))

    def _writes(self, p) -> bool | None:
        """Whether any process writes this file. Only False proves the last window is unused."""
        if p["file"] in self._writing:
            return True
        try:
            if (fd := self._claim(p)) is None:
                return True
            release(fd)
        except OSError:
            return None
        return False

    def _private(self):
        """The private files and their locks."""
        return (f for f in self.folder.glob("*.*") if f.suffix in (".sealed", ".lock"))

    @whole
    def _load(self, now=None) -> tuple[Totals | None, list[dict]]:
        record = self._read("room") or {"totals": None, "placed": []}
        if record["totals"] and "strangers" in record:
            record["totals"]["strangers"] = record["strangers"]
        totals = Totals.of(record["totals"]) if record["totals"] else None
        placed = record["placed"]
        self._ended = record.get("ended", [])
        if now is None:
            return totals, placed
        past = len(self._ended)
        self._ended = [e for e in self._ended if now < e["expires_at_ms"] + (KEPT if "result" in e else 0)]
        changed = len(self._ended) != past
        for p in placed:
            if "deleting" in p:
                changed = True
                continue
            if "file" not in p:
                if not _lasts(p, now):
                    p["deleting"] = "unknown"
                    changed = True
                continue
            try:
                size = self.path(p).stat().st_size
            except FileNotFoundError:
                size = -1
            if now >= p["expires_at_ms"] or size < p["offset"] or ("evidence" in p and size != p["sealed_bytes"]):
                p["deleting"] = "unknown"
                changed = True
            elif "standby" in p:
                at = time.monotonic()
                if at - self._renewed.setdefault(p["file"], at) >= STANDBY:
                    del p["standby"]  # for good
                    changed = True
            elif "evidence" not in p:
                at = time.monotonic()
                last, seen = self._idle.setdefault(p["file"], (at, _seen(p)))
                used = min(int(1000 * (at - last)), LOOK)
                if seen != _seen(p):  # new bytes, or another process counted this time
                    self._idle[p["file"]] = at, _seen(p)
                elif used >= 30_000 or used + p["idle"] >= LASTS:
                    p["idle"] += used
                    self._idle[p["file"]] = at, _seen(p)
                    changed = True
                if p["idle"] >= LASTS or (
                    p["received"] >= 3 * p["sealed_bytes"] and "digest" not in p and self._writes(p) is False
                ):
                    p["deleting"] = "unknown"
                    changed = True
        if changed:
            self._store(totals, placed)
        return totals, placed

    @whole
    def trim_ended(self):
        self._store(*self._load())

    def _store(self, totals, placed):
        def save():
            if totals and len(self._ended) > totals.placements:
                counts = Counter()
                limit = totals.placements
                for e in reversed(self._ended.copy()):
                    group = e["sender"] if self._knows(e["sender"]) else None
                    counts[group] += 1
                    if counts[group] > limit:
                        self._ended.remove(e)
            # Older readers pass every key in "totals" to their three-field constructor.
            kept = totals and totals._asdict()
            limits = kept.pop("strangers")._asdict() if kept else {}
            self._write("room", {"totals": kept, "strangers": limits, "placed": placed, "ended": self._ended})

        placed[:] = [p for p in placed if "deleting" not in p or "file" in p]
        save()
        for p in placed.copy():
            if "deleting" not in p:
                continue
            self._writing.discard(p["file"])
            if stops := self._delivering.get(p["file"]):
                stops.add(Stop("cancel"))  # it goes once that is over
                continue
            try:
                for file in (self.path(p), self.path(p).with_suffix(".lock")):
                    file.unlink(missing_ok=True)
            except OSError:
                continue
            self._idle.pop(p["file"], None)
            self._renewed.pop(p["file"], None)
            placed.remove(p)
            if "result" in p or "evidence" in p and p["deleting"] != "unknown":
                fields = ("sender", "hold_id", "expires_at_ms", "deleting", "result")
                self._ended.append({k: p[k] for k in fields if k in p})
            save()
        here = {_key(p) for p in placed}
        self._from = {key: addr for key, addr in self._from.items() if key in here}
        for key in self.rates.keys() - here - {None}:
            self.rates.pop(key)
            self._turns.pop(key, None)

    @whole
    def open(self, totals: Totals | None):
        """Turning off a switch also deletes the uploads and held files that it covered."""
        try:
            _, placed = self._load()
        except (ValueError, OSError):
            if totals is not None:
                raise
            (self.folder / "room.json").unlink(missing_ok=True)
            for file in self._private():
                file.unlink(missing_ok=True)
            self._from.clear()
            return
        for p in placed:
            if not totals or totals.strangers_bytes is None and not self._knows(p["sender"]):
                p.setdefault("deleting", "dropped")
        self._store(totals, placed)

    def taken(self, now=None) -> tuple[int, int]:
        """Counts placements and bytes, including blocked deletions."""
        return _taken(self._load(now_ms() if now is None else now)[1])

    def received(self, sender, id):
        """Synced payload including retries, excluding unused credit and bytes lost in a crash."""
        return next((p.get("synced_bytes", 0) for p in self._load()[1] if _key(p) == (sender, id)), None)

    def held(self):
        return sum("evidence" in p for p in self._load()[1])

    @whole
    def free(self, sender: str, hold_id=None):
        """Unpair the sender or drop just one placement."""
        totals, placed = self._load()
        for p in placed:
            if p["sender"] == sender and hold_id in (None, p["hold_id"]):
                p.setdefault("deleting", "dropped")
        if any("deleting" in p for p in placed):
            self._store(totals, placed)

    def _terminal(self, request, sender, placed):
        if request["sender"] == sender:
            for e in (*self._ended, *(p for p in placed if "result" in p)):
                if _key(e) == _key(request):
                    return _over(request, e)
        return None

    # --- Pick-up by the recipient ---

    @whole
    def present(self, sender, hold_id, recipient) -> dict | str:
        """What to show `recipient` to have it take this file, the same at every attempt. Or its
        result, if this room has it."""
        totals, placed = self._load(now_ms())
        for e in (*self._ended, *placed):
            if _key(e) != (sender, hold_id):
                continue
            if "result" in e:
                return hold.outcome(e["result"])
            if "deleting" in e or "evidence" not in e or e["request"]["recipient"] != recipient:
                break
            if "standby" in e:
                return "later"
            if "pickup_id" not in e:
                e["pickup_id"] = secrets.token_urlsafe(16)
                self._store(totals, placed)
            return {
                "type": TYPE,
                "op": "present",
                "hold_id": hold_id,
                "sender": sender,
                "pickup_id": e["pickup_id"],
                "permission": e["request"]["permission"],
                **e["evidence"],
            }
        raise ValueError("this room has no such file for that peer")

    @whole
    def presented(self, request, reply) -> str | None:
        """Takes the recipient's reply. With a valid result the file goes, in one stored step."""
        if not _echoes(request, reply):
            return None
        if reply.get("state") in ("ready", "later"):
            return reply["state"]
        totals, placed = self._load()
        p = next((p for p in placed if _key(p) == _key(request) and "evidence" in p), None)
        if not p or reply.get("state") != "ended":
            return None
        try:
            held = {"hold_id": p["hold_id"], "recipient": p["request"]["recipient"], "sender": p["sender"]}
            outcome = hold.read_result(reply.get("result"), **held, sealed_blake3=p["digest"])
        except hold.Invalid:
            return None
        p.update(deleting="ended", result=reply["result"])
        self._store(totals, placed)
        return outcome

    @contextmanager
    def delivering(self, request):
        """The path of the file and what stops its pick-up, or two None if that can't start now. A stop
        or the deadline deletes the file only after this."""
        with self.lock:
            _, placed = self._load(now_ms())
            p = next((p for p in placed if _key(p) == _key(request) and "deleting" not in p), None)
            stops = Stops()
            if p and p["file"] not in self._delivering:
                self._delivering[p["file"]] = stops
            else:
                p = None
        try:
            yield (self.path(p), stops) if p else (None, None)
        finally:
            if p:
                del self._delivering[p["file"]]
                with suppress(OSError, ValueError):  # `maintain` tries again
                    self.taken()

    async def watch(self):
        """Has the deadline of a file end its pick-up in time."""
        while True:
            with suppress(OSError, ValueError):
                self.taken()
            await asyncio.sleep(1)

    def set_rate(self, placement, rate):
        """Bytes per second for (sender, hold_id), or None for the whole room."""
        if rate is None:
            self.rates.pop(placement, None)
        elif not hold._integer(rate) or rate < 16_384:
            raise ValueError("invalid upload rate")
        else:
            self.rates[placement] = rate
        self._turns.pop(placement, None)

    async def maintain(self):
        # Discard orphaned private files only after a successful record read.
        with suppress(OSError, ValueError), self.lock:
            _, placed = self._load()
            owned = {self.path(p).stem for p in placed if "file" in p}
            for file in self._private():
                if file.stem not in owned and len(file.stem) == 32 and all(c in "0123456789abcdef" for c in file.stem):
                    file.unlink(missing_ok=True)
        while True:
            with suppress(OSError, ValueError):
                self.taken()
            await asyncio.sleep(30)

    def _knows(self, sender) -> bool:
        return bool(self.trust and self.trust.paired(sender))

    def _first_checks(self, request, sender, totals, placed) -> tuple[dict | None, bool]:
        """Checks 1 and 2: a reply if there is one already, and whether the person knows the sender."""
        denied = _reply(request, "denied")
        known = self._knows(sender)
        if terminal := self._terminal(request, sender, placed):
            return terminal, known
        if request["sender"] != sender or not totals or self.trust and self.trust.revoked(sender):
            return denied, known
        if not known and totals.strangers_bytes is None:
            return denied, known
        for p in placed:
            if (p["sender"], p["hold_id"]) == (sender, request["hold_id"]):
                if "deleting" in p:
                    return _reply(request, "full"), known
                same = all(p["request"][k] == request[k] for k in p["request"])
                return (_reply(request, "reserved", p) if same else denied), known
        return None, known

    def _stranger_fits(self, request, address, totals, placed, now) -> bool:
        if not totals or totals.strangers_bytes is None:
            return False
        limits, size = totals.strangers, request["sealed_bytes"]
        theirs = [p for p in placed if not self._knows(p["sender"])]
        most = min(limits.placements, totals.placements // 2)
        count, used = _taken(theirs)
        fair = limits.spread_when_half_full and (2 * used > totals.strangers_bytes or 2 * count > most)

        def near(other):
            return other == address or fair and other and _network(other) == _network(address)

        def fits(taken, places, bytes):
            return taken[0] < places and (bytes is None or taken[1] + size <= bytes)

        of_sender = _taken([p for p in theirs if p["sender"] == request["sender"]])
        # One from before this process started has no address, and counts for none.
        from_there = _taken([p for p in theirs if near(self._from.get(_key(p)))])
        if address == RELAYED:
            places, bytes, daily = limits.unknown_placements, limits.unknown_bytes, limits.unknown_bytes_per_day
        else:
            places, bytes, daily = limits.address_placements, limits.address_bytes, limits.address_bytes_per_day
        return (
            fits((count, used), most, totals.strangers_bytes)
            and fits(of_sender, limits.sender_placements, limits.sender_bytes)
            and not (fair and of_sender[0])
            and fits(from_there, places, bytes)
            and (daily is None or self._day.used(near, now) + size <= daily)
        )

    @staticmethod
    def _permission(request, me, now) -> hold.Permission | None:
        """The permission of this request, if it covers the placement."""
        with suppress(hold.Invalid):
            permission = hold.read_permission(request["permission"], request["recipient"])
            covers = permission.allows(request["sender"], me, request["sealed_bytes"], now)
            if covers and request["expires_at_ms"] > now:
                return permission
        return None

    @whole
    def _look(self, request, me, sender, now):
        totals, placed = self._load(now)
        for p in placed:
            if request["sender"] != sender or _key(p) != _key(request):
                continue
            if request["op"] == "stop":
                p.setdefault("deleting", "stopped")
                self._store(totals, placed)
                return _reply(request, "pending") if p in placed and "result" not in p else _over(request, p)
            if "result" in p:
                return _over(request, p)
            if "deleting" in p:
                return None
            if request["op"] == "status":
                return _reply(request, "reserved", p)
            if "file" not in p:
                break
            r = p["request"]
            denied = _reply(request, "denied")
            if request["upload_id"] != r["upload_id"]:
                return denied
            evidence = {k: request[k] for k in ("envelope", "proof")}
            if "evidence" in p:
                if evidence != p["evidence"] or request["sealed_blake3"] != p["digest"]:
                    return denied
                if "standby" in p and request["standby"]:
                    self._renewed[p["file"]] = time.monotonic()
                elif "standby" in p:
                    del p["standby"]
                    self._store(totals, placed)
                return _reply(request, "held", p)
            fd = None  # locked until the file is measured and `held` is stored
            try:
                permission = hold.read_permission(r["permission"], r["recipient"])
                if _uncertain(p, permission, now) or "digest" not in p or p["file"] in self._writing:
                    return _reply(request, "partial", p)
                if (fd := self._claim(p)) is None:
                    return _reply(request, "partial", p)
                if request["sealed_blake3"] != p["digest"]:
                    return denied
                ctx = seal.Context(
                    me, p["hold_id"], r["upload_id"], p["sealed_bytes"], p["expires_at_ms"], r["permission"]
                )
                seal.check(r["recipient"], sender, ctx, evidence, self.path(p).stat().st_size, p["digest"])
                p["evidence"] = evidence
                if request["standby"]:
                    p["standby"] = True
                    self._renewed[p["file"]] = time.monotonic()
                self._store(totals, placed)
                return _reply(request, "held", p)
            except hold.Invalid:
                return denied
            finally:
                if fd is not None:
                    release(fd)
        return self._terminal(request, sender, placed) or _reply(request, "unknown")

    @whole
    def _reserve(self, request, me, sender, address, answer: Answer, free, now) -> tuple[dict, bool]:
        """Check 6, after the app's yes. Nothing in here waits, so no other request comes between."""
        totals, placed = self._load(now)
        reply, known = self._first_checks(request, sender, totals, placed)
        if reply:
            return reply, False
        permission = self._permission(request, me, now)
        if not permission:
            return _reply(request, "denied"), False
        ends = [request["expires_at_ms"], permission.expires_at_ms, now + LONGEST]
        ends = min(ends if answer.expires_at_ms is None else [*ends, answer.expires_at_ms])
        if ends <= now:
            return _reply(request, "denied"), False
        count, used = _taken(placed)
        needs = used + request["sealed_bytes"]
        room = totals and count < totals.placements and needs <= totals.bytes
        if not room or free is None or needs - sum(p.get("offset", 0) for p in placed) > free:
            return _reply(request, "full"), False
        if not known and not self._stranger_fits(request, address, totals, placed, now):
            return _reply(request, "full"), False
        fields = ("recipient", "upload_id", "sealed_bytes", "expires_at_ms", "permission")
        new = {
            "sender": sender,
            "hold_id": request["hold_id"],
            "sealed_bytes": request["sealed_bytes"],
            "request": {k: request[k] for k in fields},
            "made_ms": now,
            "reserve_until_ms": min(ends, now + LASTS),
            "expires_at_ms": ends,
        }
        self._store(totals, [*placed, new])
        if not known:
            self._from[sender, request["hold_id"]] = address
            self._day.charge(address, request["sealed_bytes"], now)
        return _reply(request, "reserved", new), True

    async def answer(self, request, me, sender, address, decide, free, clock=now_ms) -> tuple[dict | None, bool]:
        """The reply to `request` and whether it reserved room, which is on disk then. No reply if the
        app gave no answer. `decide`: async (Request) -> Answer; `free`: () -> bytes or None."""
        check(request)
        now = clock()
        if request["op"] != "reserve":
            return self._look(request, me, sender, now), False
        totals, here = self._load(now)
        reply, known = self._first_checks(request, sender, totals, here)
        if reply:
            return reply, False
        if not known:  # before the signature, so that a refused one costs next to nothing
            may = self._requests.may_ask(address, now) and self._stranger_fits(request, address, totals, here, now)
            if not may or sender in self._asking or len(self._asking) >= QUESTIONS:
                return _reply(request, "full"), False
        permission = self._permission(request, me, now)
        if not permission:
            return _reply(request, "denied"), False
        asked = Request(
            sender,
            known,
            request["recipient"],
            permission.holder == "any",
            request["sealed_bytes"],
            request["expires_at_ms"],
            _taken(here),
            _taken([p for p in here if p["sender"] == sender]),
        )
        if not known:
            self._asking.add(sender)
        try:
            async with asyncio.timeout(ANSWER):
                answer = await decide(asked)
        except TimeoutError:
            return None, False
        finally:
            if not known:
                self._asking.discard(sender)
        if answer.word != "yes":
            return _reply(request, "full" if answer.word == "full" else "denied"), False
        return self._reserve(request, me, sender, address, answer, free(), clock())


OVER = ("denied", "gone", "expired", *hold.OUTCOMES)


def _uncertain_copy(p):
    return (p.get("commit_sent") or p.get("confirmed")) and p["state"] not in OVER


def _is_copy(p, recipient, delivery, item) -> bool:
    it = p.get("snapshot", {}).get("item", {})
    return (p["request"]["recipient"], it.get("delivery_id"), it.get("item_id")) == (recipient, delivery, item)


class Placements(Records):
    """What this sender asked of holders, on disk before it is sent. Each has a `state`: `reserving`,
    `reserved`, `full`, `denied`, `standby` or `held` (the holder has the file), `stopping`, `gone` (the
    holder has nothing of it), `expired`, or the `outcome` that the recipient signed."""

    kind = "holding"

    def _load(self, now) -> dict[str, dict]:
        sent = (self._read("sent") or {"placements": {}})["placements"]
        kept = {id: p for id, p in sent.items() if _uncertain_copy(p) or now < p["request"]["expires_at_ms"] + LONGEST}
        changed = len(kept) != len(sent)
        for p in kept.values():
            deadline = p["expires_at_ms"] if p["state"] == "reserved" else p["request"]["expires_at_ms"]
            if not _uncertain_copy(p) and p["state"] not in OVER and deadline <= now:
                p["state"] = "expired"
                changed = True
        if changed:
            self._store(kept)
        return kept

    @whole
    def invalidate_restored_holds(self):
        """Before using a restored store. Retry on failure before doing anything else."""
        holding = Holding(self.folder.parent)
        now = now_ms()
        _, permissions = holding._given(now)
        holding._keep({}, permissions)
        sent = self._load(now)
        for p in sent.values():
            if p["state"] not in OVER and not p.get("confirmed"):
                p["state"] = "stopping"
                p.pop("evidence", None)
        self._store(sent)

    def _store(self, sent):
        for p in sent.values():
            if p["state"] != "reserved" or p.get("confirmed"):
                p.pop("secret", None)
        self._write("sent", {"placements": sent})

    @whole
    def all(self, now=None) -> dict[str, dict]:
        now = now_ms() if now is None else now
        sent = self._load(now)
        for p in sent.values():
            p.pop("secret", None)
            if _uncertain_copy(p) and now >= p["expires_at_ms"]:
                p["state"] = "unconfirmed"
        return sent

    def copies(self, recipient: str, delivery: str, item: str, now=None) -> dict[str, dict]:
        """The copies of one file, each at its own holder, as in `all`. `held` and `standby` are kept."""
        return {id: p for id, p in self.all(now).items() if _is_copy(p, recipient, delivery, item)}

    @whole
    def stop_copies(self, recipient: str, delivery: str, item: str, now=None) -> int:
        """Wants all of them stopped, in one stored step: after a direct delivery, or after `saved` or
        `declined` for one of them. `Session.settle_hold` tells each holder. How many have to hear it."""
        sent = self._load(now_ms() if now is None else now)
        open = [p for p in sent.values() if _is_copy(p, recipient, delivery, item) and p["state"] not in OVER]
        for p in open:
            p["state"] = "stopping"
        if open:
            self._store(sent)
        return len(open)

    def place_file(self, me, holder, recipient, snapshot: seal.Snapshot, source, expires_at_ms):
        """The app guarantees an immutable version, also after a restart. For a copy at another holder,
        call it again with that one. Uploads at the same time each need an open `source` of their own."""
        description = snapshot.describe(source)
        return self.place(
            me, holder, recipient, seal.sealed_bytes(description["size"]), expires_at_ms, snapshot=description
        )

    @whole
    def place(self, me, holder, recipient, sealed_bytes, expires_at_ms, now=None, *, snapshot=None) -> str | None:
        """The `hold_id` of a new placement, for `Session.settle_hold`. None if no permission of the
        recipient covers it: then nobody is asked."""
        now = now_ms() if now is None else now
        if not (hold._integer(sealed_bytes) and sealed_bytes and hold._integer(expires_at_ms) and expires_at_ms > now):
            raise hold.Invalid("placement")
        given = Holding(self.folder.parent)._read(f"from-{recipient}") or {"permissions": []}
        fits = []
        for statement in given["permissions"]:
            permission = hold.read_permission(statement, recipient)
            if permission.allows(me, holder, sealed_bytes, now) and (
                snapshot is None or seal.usable(permission.seal_key)
            ):
                fits.append((permission.expires_at_ms, statement))
        if not fits:
            return None
        id = secrets.token_urlsafe(16)
        request = {
            "type": TYPE,
            "op": "reserve",
            "hold_id": id,
            "sender": me,
            "recipient": recipient,
            "upload_id": secrets.token_urlsafe(16),
            "sealed_bytes": sealed_bytes,
            "expires_at_ms": expires_at_ms,
            "permission": max(fits, key=lambda fit: fit[0])[1],
        }
        new = {"holder": holder, "state": "reserving", "confirmed_ms": None, "request": request}
        if snapshot is not None:
            new["snapshot"] = snapshot
        self._store(self._load(now) | {id: new})
        return id

    def seal_file(self, id, seed, snapshot: seal.Snapshot, source, output, *, at=None):
        """Write sealed bytes, returning the evidence only after a complete pass and durable write."""
        try:
            return seal._copy(self.segments(id, seed, snapshot, source, at=at), output)
        except OSError:
            self.stop(id)
            raise

    def segments(self, id, seed, snapshot, source, *, at=None):
        """Closing the reader on a broken connection keeps F and the immutable binding."""
        p, args = self._begin(id, seed, snapshot, source)
        try:
            evidence = yield from seal._segments(*args, at=at, previous=p.get("evidence"))
            self._finish(id, p, evidence, snapshot, source)
        except (ValueError, OSError):
            self.stop(id)
            raise
        return evidence

    @whole
    def _begin(self, id, seed, snapshot, source):
        now = now_ms()
        sent = self._load(now)
        p = sent[id]
        req = p["request"]
        if p["state"] != "reserved" or _uncertain_copy(p) or hold._public(seed) != req["sender"]:
            raise hold.Invalid("placement")
        try:
            if p.get("snapshot") != snapshot.describe(source) or now >= p["expires_at_ms"]:
                raise hold.Invalid("snapshot or deadline")
            ctx = seal.Context(
                p["holder"], id, req["upload_id"], req["sealed_bytes"], p["expires_at_ms"], req["permission"]
            )
            permission = hold.read_permission(ctx.permission, req["recipient"])
            if (
                not permission.allows(req["sender"], ctx.holder, ctx.sealed_bytes, now)
                or (self.due(id, now) or {}).get("op") != "status"
            ):
                raise hold.Invalid("permission")
            c = ctx.digest(permission).hex()
            if not p.keys() & {"context", "secret", "evidence"}:
                p.update(context=c, secret=secrets.token_hex(32))
                self._store(sent)
            if c != p.get("context") or not p.get("secret") or len(p["secret"]) != 64:
                raise hold.Invalid("state")
            if "evidence" in p and not p["evidence"]:
                raise hold.Invalid("evidence")
            return p, (seed, ctx, permission, bytes.fromhex(p["secret"]), source, snapshot.item)
        except (ValueError, OSError):
            self.stop(id)
            raise

    @whole
    def _finish(self, id, p, evidence, snapshot, source):
        now = now_ms()
        sent = self._load(now)
        if (
            p["snapshot"] != snapshot.describe(source)
            or now >= p["expires_at_ms"]
            or (self.due(id, now) or {}).get("op") != "status"
            or p != sent.get(id)
        ):
            raise hold.Invalid("changed source")
        if evidence:
            sent[id]["evidence"] = evidence
            self._store(sent)

    @whole
    def uploaded(self, id):
        """The holder confirmed the transport of the whole sealed file."""
        sent = self._load(now_ms())
        sent[id]["uploaded"] = True
        self._store(sent)

    @whole
    def commit(self, id, now=None, *, standby=False):
        """Record a possible hand-off before the first byte of commit can leave. None if it can't be sent
        now: never before the whole upload, which could not go on after it, nor on standby to a holder
        that did not say that it knows that."""
        now = now_ms() if now is None else now
        if (self.due(id, now) or {}).get("op") != "status":
            return None
        sent = self._load(now)
        p = sent[id]
        waits = p["state"] == "standby"
        if not (waits or p["state"] == "reserved" and not p.get("confirmed")) or not p.get("evidence"):
            return None
        whole = p.get("uploaded") or p.get("commit_sent")
        if not whole or standby and not (waits or p.get("has_standby")):
            return None
        r = p["request"]
        proof = seal.verify(r["recipient"], p["holder"], id, r["sender"], r["permission"], p["evidence"])
        if not p.get("commit_sent"):
            p.update(commit_sent=True, digest=proof.t.hex())
            self._store(sent)
        return {
            "type": TYPE,
            "op": "commit",
            "sender": r["sender"],
            "hold_id": id,
            "upload_id": r["upload_id"],
            "sealed_blake3": p["digest"],
            "standby": standby,
            **p["evidence"],
        }

    @whole
    def finish_sealing(self, id, state):
        """Only after the holder confirms a complete copy. A lost reply leaves the key intact."""
        sent = self._load(now_ms())
        if state not in ("held", "standby") or sent[id]["state"] != "reserved" or not sent[id].get("evidence"):
            raise hold.Invalid("confirmation")
        sent[id]["confirmed"] = state
        self._store(sent)

    @whole
    def stop(self, id: str, now=None):
        """The person or the app wants it stopped. `Session.settle_hold` tells the holder."""
        sent = self._load(now_ms() if now is None else now)
        if sent[id]["state"] not in OVER:
            sent[id]["state"] = "stopping"
            self._store(sent)

    @whole
    def due(self, id: str, now=None) -> dict | None:
        """What to say to its holder now."""
        now = now_ms() if now is None else now
        sent = self._load(now)
        placement = sent[id]
        if placement["state"] in OVER:
            return None
        request = placement["request"]
        if placement["state"] != "stopping":
            given = Holding(self.folder.parent)._read(f"from-{request['recipient']}")
            permission = hold.read_permission(request["permission"], request["recipient"])
            if _uncertain_copy(placement):
                ended = not given or any(r["id"] == permission.permission_id for r in given["revoked"])
            else:
                ended = (
                    not given
                    or request["permission"] not in given["permissions"]
                    or not permission.allows(request["sender"], placement["holder"], request["sealed_bytes"], now)
                )
            if ended:
                placement["state"] = "stopping"
                self._store(sent)
        if placement["state"] in ("reserving", "full"):
            return request
        op = "stop" if placement["state"] == "stopping" else "status"
        return {"type": TYPE, "op": op, "hold_id": id, "sender": request["sender"]}

    @whole
    def heard(self, request: dict, reply: dict | None, now=None) -> bool:
        """Takes the holder's reply to `request`. False if it counts as none."""
        now = now_ms() if now is None else now
        if not reply or not _echoes(request, reply):
            return False
        sent = self._load(now)
        placement = sent.get(request["hold_id"])
        if not placement:
            return False
        was, said = placement["state"], (request["op"], reply.get("state"))
        if said[1] == "ended":
            r = placement["request"]
            held = {k: r[k] for k in ("hold_id", "recipient", "sender")}
            try:  # whoever brought it
                outcome = hold.read_result(reply.get("result"), **held, sealed_blake3=placement.get("digest", ""))
            except hold.Invalid:
                return False
            if was not in hold.OUTCOMES or outcome == "saved":  # which wins over any other
                placement.update(state=outcome, result=reply["result"])
        elif was in hold.OUTCOMES:
            return True  # a holder can't take it back
        elif said[1] in ("standby", "held", "partial") and said[0] in ("reserve", "status", "commit"):
            if (
                reply.get("upload_id") != placement["request"]["upload_id"]
                or reply.get("expires_at_ms") != placement.get("expires_at_ms")
                or was in OVER
            ):
                return False
            if said[1] != "partial":
                if not placement.get("commit_sent") or reply.get("sealed_blake3") != placement.get("digest"):
                    return False
                if said[1] == "standby" and placement.get("confirmed") == "held":
                    return False  # there is no way back
                if was != "stopping":
                    placement.update(state=said[1], confirmed=said[1])
            elif placement.get("confirmed") and was != "stopping":
                placement["state"] = "unconfirmed"
            else:
                placement["has_standby"] = reply.get("standby") is True
        elif said == ("commit", "denied"):
            placement["state"] = "stopping"
        elif said == ("stop", "pending"):
            return False
        elif (
            said in (("reserve", "stopped"), ("status", "stopped"), ("commit", "stopped"))
            or said[1] == "dropped"
            and said[0] in ("reserve", "status", "commit", "stop")
        ):
            placement["state"] = "gone"
        elif said in (("reserve", "reserved"), ("status", "reserved")):
            until, ends = reply.get("reserve_until_ms"), reply.get("expires_at_ms")
            if until is None or ends is None or ends > placement["request"]["expires_at_ms"]:
                return False
            if was in ("stopping", "gone", "denied"):  # it came late: this peer wants no room any more
                placement["state"] = "stopping"
            elif _uncertain_copy(placement):
                if said[0] == "status":
                    placement["state"] = "unconfirmed"
            elif was == "reserved" and "context" in placement and ends != placement["expires_at_ms"]:
                placement["state"] = "stopping"
            elif was != "expired":
                placement |= {"state": "reserved", "reserve_until_ms": until, "expires_at_ms": ends}
                placement["has_standby"] = reply.get("standby") is True
        elif said in (("reserve", "full"), ("reserve", "denied")):
            if was in ("reserving", "full"):
                placement["state"] = said[1]
        elif said in (("status", "unknown"), ("commit", "unknown")):
            if _uncertain_copy(placement) and was != "stopping":
                placement["state"] = "unconfirmed"
            elif was == "reserved":
                placement["state"] = "gone"
        elif said in (("stop", "stopped"), ("stop", "unknown")):
            placement["state"] = "gone"
        else:
            return False
        placement["confirmed_ms"] = now
        self._store(sent)
        return True
