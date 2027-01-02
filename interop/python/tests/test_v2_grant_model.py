"""Model tests for receive grants (docs/protocol/extensions/receive-grants.md, "What the random tests
check"). The model is written from that page: what it expects is worked out here, and never read from
the records of the peer."""

import asyncio
import itertools
import os
import queue
import shutil
import tempfile
import time
from collections.abc import Callable
from contextlib import suppress
from dataclasses import dataclass, field, replace
from pathlib import Path

import pytest
from hypothesis import HealthCheck, Phase, seed, settings
from hypothesis import strategies as st
from hypothesis.stateful import RuleBasedStateMachine, rule, run_state_machine_as_test

from peerdrop_py import peer as peer_module
from peerdrop_py.v2 import receive, route, send, trust
from peerdrop_py.v2.send import push
from second import ACTS, Second
from test_v2_pair import Device, until

HOUR = 60 * 60 * 1000
DAY = 24 * HOUR
SIZES = (0, 300, 600, 1000, 1001)
FLOOR = 1000  # the free space that must stay
LIMITS = (
    {"files": 3, "file_size": 1000, "daily_deliveries": 3, "daily_bytes": 2000, "at_once": 1},
    {"files": 3, "file_size": 1000, "daily_deliveries": 2, "daily_bytes": 5000, "at_once": 2},
    {"files": 2, "file_size": 1000, "daily_deliveries": 9, "daily_bytes": 1500, "at_once": 2},
    {"files": 3, "file_size": 1000, "daily_deliveries": 2, "daily_bytes": 5000, "at_once": 2, "routes": "anywhere"},
)
MEANWHILE = (
    "revoke", "pause", "unpair", "replace", "smaller", "end", "crash", "swap", "space", "leave", "clock_back",
)  # fmt: skip
if os.name == "nt":  # the peer holds the folder open, and Windows lets nobody move it then
    MEANWHILE = tuple(what for what in MEANWHILE if what != "swap")
ENDS = (None, None, 2 * HOUR, 30 * HOUR)
BY_PEOPLE = "revoke", "pause", "unpair", "replace", "smaller"  # those of MEANWHILE that a second process can do
ENDINGS = "sent", "given back", "dies"  # how a delivery of the second process ends


@dataclass
class Grant:
    pairing: int
    folder: int  # which folder, whatever has its path now
    slot: int
    made: int
    ends: int | None
    limits: dict
    ended: bool = False
    revoked: bool = False


@dataclass
class Use:
    delivery: str
    at: int
    size: int
    every: bool


@dataclass
class Delivery:
    """What the receiver remembers of one."""

    names: frozenset
    by: str
    saved: set = field(default_factory=set)


@dataclass
class Guest:
    device: Device
    pairing: int | None = None  # its number, as each yes of a person is another one
    old: tuple | None = None  # the number and the record of the last one that ended
    grant: Grant | None = None
    uses: list[Use] = field(default_factory=list)
    last_use: int = 0
    sent: list[dict] = field(default_factory=list)  # the sizes of each delivery, by name
    known: dict[str, Delivery] = field(default_factory=dict)


@dataclass
class Runs:
    """A delivery that runs, and how much it may still write."""

    guest: Guest
    delivery: str
    size: int
    granted: bool
    away: bool = False  # in the second process


@dataclass(frozen=True)
class Offer:
    """One offer and its surroundings. `older`: an earlier delivery again, or a new one. `part`: which
    of its files a retry names, or "more" for a file that it did not have. `meanwhile` happens between
    the count and `accept`, and `during` once `accept` is out. `breaks`: its last file fails."""

    sizes: tuple = (300,)
    older: int | None = None
    part: str = "all"
    says: str = "yes"
    breaks: bool = False
    meanwhile: str | None = None
    during: str | None = None


class GrantMachine(RuleBasedStateMachine):
    base_dir: Path
    now_runs: "GrantMachine | None" = None
    second: Second | None = None  # one for all rounds, until it dies
    # The list never changes, and `step` fits a choice to the state: see test_v2_delivery_model.py.
    WEIGHTS = {
        "offer": 20,
        "two": 12,
        "retry": 14,
        "grant": 5,
        "revoke": 1,
        "pause": 1,
        "go_on": 6,
        "unpair": 1,
        "pair": 1,
        "bring_back": 1,
        "clock": 7,
        "leave": 1,
        "come_back": 3,
        "swap": 2,
        "swap_back": 2,
        "space": 1,
        "restart": 1,
        "away": 8,
        "race": 12,
        "over": 2,
        "stopped": 1,
    }
    CHOICES = tuple(name for name, weight in WEIGHTS.items() for _ in range(weight))

    def __init__(self):
        super().__init__()
        self.trace: list[str] = []
        self.loop = asyncio.new_event_loop()
        self.root = Path(tempfile.mkdtemp(dir=self.base_dir))
        self.now, self.local, self.paused, self.free = 1_798_700_000_000, True, False, 10**6
        self.numbers = itertools.count(1)
        self.runs: list[Runs] = []
        self.where: dict[str, int | str] = {}  # each saved file -> its folder, or "inbox"
        self.folders: dict[int, Path] = {}  # each folder that was ever made -> where it is now
        self.slots = [0, 0]  # which folder has each of the two paths
        self.moved: list[list[int]] = [[], []]
        self.gates: dict[str, asyncio.Event] = {}
        self.breaks: set[str] = set()
        self.meanwhile = None
        # Who does what a person does: "here", "there" in the second process, or that one "later": while
        # this process writes the record `at`.
        self.who, self.at = "here", "uses-"
        self.then: Callable[[], None] | None = None  # what the second process does during a step of this one
        self.race: tuple | None = None
        self.answers: list = []  # what the second process must still say
        for slot in 0, 1:
            self._new_folder(slot)
        GrantMachine.now_runs = self
        self.loop.run_until_complete(self._start())

    async def _start(self):
        self.host = await Device("host", self.root / "host").start()
        self._set_up()
        self.host.peer.trust.grants.set(must_stay_free=FLOOR)
        names = "phone", "laptop"
        self.guests = [Guest(await Device(name, self.root / name).start()) for name in names]
        for guest in self.guests:
            guest.device.peer.attempts = 1
            self._pair(guest)
            self._grant(guest, 0, LIMITS[2], None)  # else most steps would find none

    def _set_up(self):
        peer = self.host.peer
        peer.receive_grants, peer.ask, peer.free = True, self._ask, lambda root: self.free
        fits = peer._fits

        def between(root, held):
            """The last thing before the grant is read again."""
            if self.meanwhile and peer.trust.grants.own:
                act, self.meanwhile = self.meanwhile, None
                act()
            return fits(root, held)

        peer._fits = between
        write = peer.trust.grants._write

        def slow(name, record):
            """Between the check of this process and its count, the second one tries something too."""
            if self.race and name.startswith(self.at):
                self._tell()
                with suppress(queue.Empty):  # it waits, as this process has the lock
                    self._heard(0.05)
            write(name, record)

        peer.trust.grants._write = slow

    # --- The second process ---

    def _person(self, what: str, *args, says=None):
        """What a person does, in one of the two processes. The model has it already."""
        if self.who == "later":
            self.race = what, args
            self.answers.append(says)
        elif self.who == "there":
            self.race = what, args
            self.answers.append(says)
            self._raced()
        else:
            if then := self.then:
                self._later(then)
            ACTS[what](self.host.peer.trust.grants, *args)
            if then:
                self._raced()

    def _later(self, then: Callable[[], None]):
        who, self.who, self.then = self.who, "later", None
        then()
        self.who = who

    def _tell(self):
        assert self.race
        if not GrantMachine.second:
            GrantMachine.second = Second()
        (what, args), self.race = self.race, None
        GrantMachine.second.tell(self.root / "host" / "home", self.now, what, *args)

    def _heard(self, patience=20.0):
        assert GrantMachine.second
        said = GrantMachine.second.says(patience)
        if said != (want := self.answers.pop(0)):
            self._fail("limits-hold", f"the second process says {said}, not {want}")

    def _raced(self):
        """The second process is done, also if this one wrote nothing that it could meet."""
        if self.race:
            self._tell()
        if self.answers:
            self._heard()

    def _dies(self):
        assert GrantMachine.second
        GrantMachine.second.die()
        GrantMachine.second = None
        self.runs = [run for run in self.runs if not run.away]

    def _take(self, guest: Guest, sizes: tuple, stops=False):
        """The second process takes a new delivery. `stops`: it dies before it counts."""
        delivery, named = f"other-{next(self.numbers)}", {str(n): size for n, size in enumerate(sizes)}
        says = None
        if guest.grant and guest.pairing:
            says = self._why(guest, delivery, named, None) or ("counts" if stops else "accept")
        if says == "accept":
            self._count(guest, [Use(delivery, self.now, sum(sizes), True)])
            self.runs.append(Runs(guest, delivery, sum(sizes), True, away=True))
        self._person("take", guest.device.peer.id, delivery, sizes, self.local, self.free, stops, says=says)

    def _over(self, how: str):
        """The oldest delivery of the second process ends."""
        if run := next((run for run in self.runs if run.away), None):
            if how == "dies":
                return self._dies()
            self.runs.remove(run)
            if how == "given back":
                run.guest.uses = [use for use in run.guest.uses if use.delivery != run.delivery]
            self.who = "there"
            self._person("end", run.delivery, how == "sent")

    def teardown(self):
        async def close():
            for device in (self.host, *(guest.device for guest in self.guests)):
                await device.stop()

        try:
            self.loop.run_until_complete(close())
        finally:
            if GrantMachine.second and (self.answers or any(run.away for run in self.runs)):
                self._dies()
            GrantMachine.now_runs = None
            self.loop.close()
            shutil.rmtree(self.root, ignore_errors=True)

    def _fail(self, rule: str, message: str):
        raise AssertionError(f"{rule}: {message}; steps={self.trace}")

    # --- The model ---

    def _why(self, guest: Guest, delivery: str, sizes: dict, by: str | None) -> str | None:
        """The word of G3 for an offer of a paired peer with a grant. None: it is covered. `by` is who said
        yes to this delivery before the offer."""
        grant, now = guest.grant, self.now
        assert grant
        limits, counting = grant.limits, [use for use in guest.uses if use.at > now - DAY]
        if word := self._ended(guest):
            return word
        if now < grant.made or now < guest.last_use:
            return "clock"
        if by == "person":
            return "asked_before"
        if len(sizes) > limits["files"]:
            return "files"
        if max(sizes.values()) > limits["file_size"]:
            return "file_size"
        if not self._is_free(guest, delivery, by):
            if len(counting) + 1 > limits["daily_deliveries"]:
                return "daily_deliveries"
            if sum(use.size for use in counting) + sum(sizes.values()) > limits["daily_bytes"]:
                return "daily_bytes"
        if sum(run.granted and run.guest is guest for run in self.runs) >= limits["at_once"]:
            return "at_once"
        if self.slots[grant.slot] != grant.folder:
            return "folder"
        if self._room() - sum(sizes.values()) < FLOOR:  # of every item, also one that was saved
            return "free_space"
        return None if self.local or limits.get("routes") == "anywhere" else "not_local"

    def _ended(self, guest: Guest) -> str | None:
        """The rows that also end what runs. Who looks sees an end that passed, and that stays."""
        grant = guest.grant
        assert grant
        if grant.ends is not None and self.now >= grant.ends:
            grant.ended = True
        rows = {
            "paused": self.paused,
            "revoked": grant.revoked,
            "pairing_ended": grant.pairing != guest.pairing,
            "ended": grant.ended,
        }
        return next((word for word, holds in rows.items() if holds), None)

    def _is_free(self, guest: Guest, delivery: str, by: str | None) -> bool:
        counted = any(u.delivery == delivery and u.every and u.at > self.now - DAY for u in guest.uses)
        return by == "grant" and counted

    def _count(self, guest: Guest, uses: list[Use]):
        """Counting forgets what ran out, also if the use is given back then. So a clock that was set
        forward opens a new day early, and a new grant after it was set right does not bring those uses
        back: the page allows both."""
        guest.uses = [*(use for use in guest.uses if use.at > self.now - DAY), *uses]
        guest.last_use = self.now

    def _room(self, away=True) -> int:
        """Only a grant counts what the second process may still write."""
        return self.free - sum(run.size for run in self.runs if away or not run.away)

    # --- What the person and the world do ---

    def _pair(self, guest: Guest):
        self.host.peer.trust.pin(guest.device.peer.id, [], guest.device.name)
        guest.pairing = next(self.numbers)

    def _unpair(self, guest: Guest):
        id = guest.device.peer.id
        record = self.host.peer.trust.paired(id)
        if guest.pairing:
            guest.old, guest.pairing = (guest.pairing, record), None
        if guest.grant:
            guest.grant.revoked = True
        self._person("unpair", id, says=bool(record) if self.who != "here" else None)

    def _revoke(self, guest: Guest):
        if guest.grant:
            guest.grant.revoked = True
        self._person("revoke", guest.device.peer.id)

    def _pause(self, paused=True):
        self.paused = paused
        self._person("pause", paused)

    def _grant(self, guest: Guest, slot: int, limits: dict, ends: int | None):
        if not guest.pairing:
            return
        at = None if ends is None else self.now + ends
        path = self.folders[self.slots[slot]]
        guest.grant = Grant(guest.pairing, self.slots[slot], slot, self.now, at, limits)
        for use in guest.uses:
            use.at = min(use.at, self.now)
        guest.last_use = min(guest.last_use, self.now)
        self._person("make", guest.device.peer.id, str(path), at or "never", limits)

    def _new_folder(self, slot: int):
        number = self.slots[slot] = next(self.numbers)
        self.folders[number] = self.root / f"drop-{slot}"
        self.folders[number].mkdir()

    def _aside(self, slot: int) -> int:
        while os.name == "nt" and any(run.away for run in self.runs):
            self._over("sent")  # as at MEANWHILE: a running delivery holds its folder
        number = self.slots[slot]
        self.folders[number] = self.folders[number].rename(self.root / f"moved-{number}")
        return number

    def _swap(self, slot: int):
        self.moved[slot].append(self._aside(slot))
        self._new_folder(slot)

    def _clock(self, guest: Guest, by):
        if by == "edge":  # the moment when the oldest use runs out
            counting = [use.at for use in guest.uses if use.at > self.now - DAY]
            self.now = min(counting, default=self.now - DAY) + DAY
        else:
            self.now += by

    def _happens(self, what: str, guest: Guest):
        """Something after which a grant does not cover the offer any more."""
        grant = guest.grant
        assert grant
        if what == "revoke":
            self._revoke(guest)
        elif what == "pause":
            self._pause()
        elif what == "unpair":
            self._unpair(guest)
        elif what == "replace":
            self._grant(guest, grant.slot, grant.limits, None)
        elif what == "smaller":  # a new grant that does not cover much
            self._grant(guest, grant.slot, grant.limits | {"file_size": 1}, None)
        elif what == "swap":
            self._swap(grant.slot)
        elif what == "space":
            self.free = FLOOR - 1
        elif what == "leave":
            self.local = False
        elif what == "clock_back":
            self.now -= HOUR
        elif what == "end":
            self.now = self.now + HOUR if grant.ends is None else max(self.now, grant.ends)

    # --- Offers ---

    async def _ask(self, offer):
        self.asked.append(offer)
        says = self.says
        return [offer["items"][0]["id"]] if says == "some" else says == "yes"

    def _prepare(self, guest: Guest, offer: Offer) -> tuple[str, dict]:
        """The id of the delivery and the sizes of the files that this offer names. They are on disk."""
        if offer.older is None or not guest.sent:
            number = len(guest.sent)
            guest.sent.append({f"{guest.device.name}-{number}-{n}": size for n, size in enumerate(offer.sizes)})
            part = "all"
        else:
            number, part = len(guest.sent) - 1 - offer.older % len(guest.sent), offer.part
        sizes = dict(guest.sent[number])
        if part == "more":
            sizes[f"{guest.device.name}-{number}-more"] = 1
        elif part in ("first", "last"):
            name = list(sizes)[0 if part == "first" else -1]
            sizes = {name: sizes[name]}
        folder = self.root / "sources"
        folder.mkdir(exist_ok=True)
        for name, size in sizes.items():
            if not (folder / name).exists():
                (folder / name).write_bytes(name[-1:].encode() * size)
        return f"{guest.device.name}-{number}", sizes

    async def _push(self, guest: Guest, delivery: str, sizes: dict):
        paths = [self.root / "sources" / name for name in sizes]
        return await push(guest.device.peer, self.host.link, paths, delivery=delivery)

    async def _offer(self, guest: Guest, offer: Offer, beside=None, rival=False):
        """One offer from its first word to the last, which must go as the model says. `beside` runs
        while its files wait."""
        delivery, sizes = self._prepare(guest, offer)
        known, grant = guest.known.get(delivery), guest.grant
        asked, self.says = len(self.asked), offer.says
        by = known.by if known else None  # the repeated check also sees it as it was before the offer
        new = {name: size for name, size in sizes.items() if not known or name not in known.saved}
        last, happened = list(sizes)[-1], []
        end, granted, why, asks = "saved", False, None, False

        # What must happen, in this order.
        if not guest.pairing:
            end = "unauthorized"
        elif known and not sizes.keys() <= known.names:
            end = "delivery_conflict"
        elif new:
            why = self._why(guest, delivery, sizes, by) if grant else None
            granted, asks = bool(grant and not why), not grant or bool(why)
        counts = granted and not self._is_free(guest, delivery, by)
        use = Use(delivery, self.now, sum(sizes.values()), not known or sizes.keys() == known.names)
        meanwhile = offer.meanwhile if granted else None
        anywhere = grant and grant.limits.get("routes") == "anywhere"
        if meanwhile == "leave" and anywhere:
            meanwhile = None  # leaving does not interrupt this grant
        if meanwhile == "end" and grant and grant.ends is None:
            meanwhile = None
        if meanwhile == "clock_back" and not counts:
            meanwhile = None  # a free retry moves no time, so this may be after the last use
        late = bool(meanwhile in BY_PEOPLE and self.who == "there" and counts)
        if meanwhile:
            if counts:
                self._count(guest, [use] if meanwhile == "crash" else [])

            def act():
                happened.append(meanwhile)
                if late:
                    return self._raced()
                if meanwhile != "crash":
                    return self._happens(meanwhile, guest)
                for run in self.host.peer.trust.grants.own.values():
                    run.sent = True  # nobody is left to give the use back
                raise RuntimeError("a crash")

            self.meanwhile = act
            granted = False
            if meanwhile == "crash":
                end = "crash"
            elif meanwhile == "unpair":
                end = "unauthorized"
            else:
                asks = True  # `why` is known only once it happened

        takes = dict(new)
        if asks and offer.says == "no":
            end = "user_declined"
        elif asks and offer.says == "some":
            first = min(sizes, key=list(sizes).index)
            takes = {name: size for name, size in new.items() if name == first}
            if not takes:
                end = "user_declined"
        room = FLOOR - 1 if meanwhile == "space" else self._room(away=False)
        if asks and end == "saved" and sum(takes.values()) and sum(takes.values()) > room:
            end = "storage_full"
        if asks and end in ("saved", "storage_full") and known:
            known.by = "person"
        runs = bool(new) and end == "saved"
        if runs:
            if granted and counts:
                self._count(guest, [use])
            known = guest.known.setdefault(delivery, Delivery(frozenset(sizes), "grant" if granted else "person"))
        during = offer.during if runs and granted and last in takes else None
        if during == "leave" and anywhere:
            during = None
        if during == "end" and grant and grant.ends is None:
            during = None
        held = Runs(guest, delivery, sum(takes.values()), granted)
        if runs and (during or beside):
            # Beside another offer all files wait, so that the model knows what is still to write.
            self.gates = {name: asyncio.Event() for name in (takes if beside else [last])}
        if offer.breaks and not during:
            self.breaks = {last}
        if late:
            self.at = "uses-"
            self._later(lambda: self._happens(meanwhile, guest))
        elif then := self.then:
            # A delivery of the second process has to see the use of this one, and that it runs. What
            # ends a grant comes after the offer here: MEANWHILE has it in between.
            between, held.size = granted and counts and rival, sum(sizes.values())
            self.at = "uses-" if between else "grant-"
            self.runs += [held] * between
            self._later(then)
            if between:
                self.runs.remove(held)

        pushing = asyncio.create_task(self._push(guest, delivery, sizes))
        if self.gates:
            gates, self.waits = list(self.gates.values()), 0
            await until(lambda: pushing.done() or self.waits == len(gates))
            if during:
                await until(lambda: self._files().keys() >= takes.keys() - {last})
                if during == "leave":
                    self.local = False
                else:
                    self._happens(during, guest)
                    self._ended(guest)
            else:
                assert beside
                self.runs.append(held)
                await beside()
                self.runs.remove(held)
                self.breaks = {last} if offer.breaks else set()
                for gate in gates:
                    gate.set()
        elif beside:
            await pushing
            await beside()
        out = await pushing
        self.gates, self.breaks, self.meanwhile = {}, set(), None
        self._raced()
        if meanwhile and happened != [meanwhile]:
            shown = [o.get("not_covered") for o in self.asked[asked:]]
            self._fail("else-ask", f"{delivery} was covered, and the peer did not take it: asked {shown}, ended {out}")
        if meanwhile and asks:
            # The whole check again. A grant that was only replaced has no word of its own.
            why = self._why(guest, delivery, sizes, by) or "revoked"
        shown = [o.get("not_covered") for o in self.asked[asked:] if o["delivery_id"] == delivery]
        if shown != ([why] if asks else []):
            rule = "asked-stays-asked" if why == "asked_before" else "else-ask"
            rule = "ended-stays-ended" if why in ("revoked", "ended") else rule
            rule = "limits-hold" if why in ("daily_deliveries", "daily_bytes") else rule
            rule = "only-its-device" if why == "pairing_ended" else rule
            self._fail(rule, f"{delivery} was asked about with {shown}, not {[why] if asks else []}")
        if "leave" in (during, meanwhile):
            self.local = True
        if end not in ("saved", "crash") and out.get("declined") != end:
            self._fail("else-ask", f"{delivery} ended with {out}, not {end}")
        if runs:
            assert known
            stopped = {last} if during or offer.breaks else set()
            place = grant.folder if granted and grant else "inbox"
            for name in takes.keys() - stopped:
                known.saved.add(name)
                self.where[name] = place
            if during:
                status = {item["path"]: item["status"] for item in out["items"]}[last]
                if status != ("paused" if during == "leave" else "cancelled"):
                    self._fail("ended-stays-ended", f"{during} while {delivery} ran left it {status}")

    def _files(self) -> dict:
        """Each file that came in, and where it is."""
        found = {}
        places = {"inbox": self.host.home / "in"} | self.folders
        for place, folder in places.items():
            for file in folder.glob("*") if folder.exists() else ():
                if file.is_file():
                    found[file.name] = place
        return found

    def _check(self):
        if (found := self._files()) != self.where:
            self._fail("only-its-device", f"files are in {found}, not {self.where}")
        grants = self.host.peer.trust.grants
        with grants.lock:
            running = len(grants._running())
        if grants.own or running != sum(run.away for run in self.runs):
            self._fail("limits-hold", "something still counts as running, or no longer does")
        for guest in self.guests:  # what the steps could not show yet
            id = guest.device.peer.id
            if not guest.grant:
                continue
            uses = grants._uses(id)["uses"]
            got = sorted(
                (u["delivery"], u["at_ms"], u["bytes"], u["every"]) for u in uses if u["at_ms"] > self.now - DAY
            )
            want = sorted((u.delivery, u.at, u.size, u.every) for u in guest.uses if u.at > self.now - DAY)
            if got != want:
                self._fail("limits-hold", f"{guest.device.name} has the uses {got}, not {want}")
            stored = grants._read(f"grant-{id}")
            if stored["routes"] != guest.grant.limits.get("routes", "local"):
                self._fail("only-its-device", f"the route of {guest.device.name} changed")
            if (stored["revoked"], stored["ended"]) != (guest.grant.revoked, guest.grant.ended):
                self._fail("ended-stays-ended", f"the grant of {guest.device.name} is {stored}, not {guest.grant}")

    # --- The steps ---

    async def _act(self, name, guest, other, offer, second, slot, limits, ends, by, free, race):
        self.asked = []
        if name == "race":
            first, then, self.at = race

            def act():
                if then == "take":
                    self._take(other, second)
                elif then == "grant":
                    self._grant(other, slot, limits, ends)
                elif then == "revoke":
                    self._revoke(other)
                else:
                    self._pause(then == "pause")

            self.then = act
            if first == "offer":
                plain = replace(offer, meanwhile=None, during=None)
                await self._offer(guest, plain, rival=then == "take")
            else:
                await self._act(first, guest, other, offer, second, slot, limits, ends, by, free, race)
            if (left := vars(self)["then"]) is not None:  # this process had nothing to do
                self._later(left)
                self._raced()
        elif name in ("away", "stopped"):
            self.who = "there"
            self._take(guest, second, stops=name == "stopped")
            if name == "stopped":
                self._dies()
        elif name == "over":
            self._over(by)
        elif name == "offer":
            await self._offer(guest, offer)
        elif name == "two":
            first = Offer(offer.sizes, says=offer.says, breaks=offer.breaks)

            async def beside():
                gates, self.gates = self.gates, {}
                waits, self.beside = self.beside, gates
                await self._offer(other, Offer(second, says=offer.says))
                self.gates, self.beside = gates, waits

            await self._offer(guest, first, beside)
        elif name == "grant":
            if not guest.pairing:
                self._pair(guest)
            self._grant(guest, slot, limits, ends)
        elif name == "revoke":
            self._revoke(guest)
        elif name in ("pause", "go_on"):
            self._pause(name == "pause")
        elif name == "unpair":
            self._unpair(guest)
        elif name == "pair":
            self._pair(guest)
        elif name == "bring_back":  # an app brings a contact back with the same pairing time
            if guest.old and not guest.pairing:
                guest.pairing, record = guest.old
                self.host.peer.trust._write(guest.device.peer.id, record)
        elif name == "clock":
            self._clock(guest, by)
        elif name in ("leave", "come_back"):
            self.local = name == "come_back"
        elif name == "swap":
            self._swap(slot)
        elif name == "swap_back":
            if self.moved[slot]:
                self._aside(slot)
                number = self.slots[slot] = self.moved[slot].pop()
                self.folders[number] = self.folders[number].rename(self.root / f"drop-{slot}")
        elif name == "space":
            self.free = free
        elif name == "restart":
            # All three: see test_v2_pairing_model.py.
            devices = self.host, *(guest.device for guest in self.guests)
            for device in devices:
                await device.stop()
            for device in devices:
                await device.start()
                device.peer.attempts = 1
            self._set_up()
        self._check()

    beside: dict = {}
    waits = 0
    says = "yes"
    asked: list

    def step(
        self, name, guest=0, other=0, offer=Offer(), second=(300,), slot=0, limits=0, ends=None, by=HOUR, free=10**6,
        there=False, race=("offer", "take", "uses-"),
    ):  # fmt: skip
        self.trace.append(
            f"{name} {guest} {other} {offer} {second} slot={slot} {limits} {ends} {by} {free} there={there} {race}"
        )
        guests = self.guests[guest], self.guests[other]
        self.who = "there" if there and name != "race" else "here"
        act = self._act(name, *guests, offer, second, slot, LIMITS[limits], ends, by, free, race)
        self.loop.run_until_complete(self._in_time(act))

    def _mend(self, guest, slot, limits, ends, anew=False):
        """Ends what would hide the later rows of G3 from an offer, as the first row that holds wins."""
        while any(run.away for run in self.runs):
            self.step("over", by="sent")
        if self.paused:
            self.step("go_on")
        if not self.local:
            self.step("come_back")
        if self.free < 10**6:
            self.step("space")
        on = self.guests[guest]
        grant = on.grant
        over = not grant or grant.revoked or grant.ended or (grant.ends is not None and self.now >= grant.ends)
        moved = not grant or self.slots[grant.slot] != grant.folder
        if anew or over or moved or not on.pairing or grant.pairing != on.pairing:
            self.step("grant", guest, slot=slot, limits=limits, ends=ends)
        assert on.grant
        if sum(use.at > self.now - DAY for use in on.uses) >= on.grant.limits["daily_deliveries"]:
            self.step("clock", guest, by="edge")

    async def _in_time(self, act):
        try:
            async with asyncio.timeout(20):
                await act
        except TimeoutError:
            self._fail("else-ask", "this step never ended")

    @rule(
        name=st.sampled_from(CHOICES),
        guest=st.sampled_from((0, 0, 0, 1)),
        other=st.sampled_from((0, 0, 1)),
        offer=st.builds(
            Offer,
            sizes=st.lists(st.sampled_from(SIZES[:4]), min_size=1, max_size=4).map(tuple)
            | st.lists(st.sampled_from(SIZES), min_size=1, max_size=2).map(tuple),
            older=st.sampled_from((None, None, 0, 0, 0, 1)),
            part=st.sampled_from(("all", "all", "all", "last", "last", "first", "more")),
            says=st.sampled_from(("yes", "yes", "some", "no")),
            breaks=st.sampled_from((False, True, True)),
            meanwhile=st.sampled_from((None,) * 14 + MEANWHILE),
            during=st.sampled_from((None,) * 12 + ("revoke", "pause", "unpair", "replace", "end", "leave")),
        ),
        second=st.lists(st.sampled_from(SIZES), min_size=1, max_size=2).map(tuple),
        slot=st.sampled_from((0, 0, 1)),
        limits=st.sampled_from((0, 1, 2, 2, 3)),
        ends=st.sampled_from(ENDS),
        by=st.sampled_from((HOUR, 23 * HOUR, 25 * HOUR, "edge", "edge", -HOUR)),
        free=st.sampled_from((10**6, 10**6, 2500, 1600)),
        mend=st.sampled_from((True, True, True, False)),
        there=st.booleans(),
        race=st.tuples(
            st.sampled_from(("offer", "offer", "offer", "grant", "revoke", "pause", "go_on")),
            st.sampled_from(("take", "take", "take", "grant", "revoke", "pause", "go_on")),
            st.sampled_from(("uses-", "grant-", "settings")),
        ),
        how=st.sampled_from(("sent", "given back", *ENDINGS)),
    )
    def act(self, name, guest, other, offer, second, slot, limits, ends, by, free, mend, there, race, how):
        """One step, or a few that seldom follow each other by chance."""
        if name in ("offer", "two", "retry", "away", "race", "stopped") and mend:
            if name == "race":
                limits, other = limits or 1, guest  # with room for a second one: then both may count
            self._mend(guest, slot, limits, ends, anew=name in ("two", "race"))
        if name == "two" and mend:
            self._mend(other, slot, limits, ends, anew=True)
            self.step("space", free=free)
        if name == "over":
            by = how
        if name == "away" and mend:  # and an offer to this process meanwhile
            self._mend(other, slot, limits, ends)
            self.step("space", free=free)
            self.step("away", other, second=second)
            self.step("offer", guest, offer=Offer(offer.sizes))
            return self.step("over", by=how)
        if name == "retry":
            self.step("offer", guest, offer=Offer(offer.sizes, says=offer.says, breaks=True))
            if offer.says == "no":  # the person says yes in between, and the grant counts again
                self.step("pause")
                self.step("offer", guest, offer=Offer(older=0, part=offer.part, breaks=True))
                self.step("go_on")
            elif offer.says == "some":
                self.step("clock", guest, by="edge")
                self.step("offer", guest, offer=Offer(older=0, part="last", breaks=True))
            else:
                self.step("space", free=min(free, 2500))
            self.step("offer", guest, offer=Offer(older=0))
            return
        self.step(name, guest, other, offer, second, slot, limits, ends, by, free, there, race)
        if name == "offer" and offer.meanwhile and by in (-HOUR, "edge"):
            self.step("clock", guest, by=-HOUR)
            self.step("offer", guest)


@pytest.fixture(autouse=True)
def machine(tmp_path, monkeypatch):
    """Files that wait or fail on the host, and a local path that comes at once or never."""
    take = receive.Serving._take

    async def held(self, inc, item, header, stream, board):
        on = GrantMachine.now_runs
        if on and self.peer is on.host.peer:
            if gate := on.gates.get(item["path"]) or on.beside.get(item["path"]):
                on.waits += 1
                await gate.wait()
            if item["path"] in on.breaks:
                await receive.stop(stream)
                return inc.settle(item["id"], "failed", "not_received")
        return await take(self, inc, item, header, stream, board)

    gather = send.gather

    def numbered(*args):
        """A file keeps its id in an offer that names only a part of its delivery."""
        items, sources = gather(*args)
        ids = {i["id"]: i["path"].rpartition("-")[2].replace("more", "9") for i in items}
        return [i | {"id": ids[i["id"]]} for i in items], {ids[id]: file for id, file in sources.items()}

    monkeypatch.setattr(send, "gather", numbered)
    monkeypatch.setattr(receive.Serving, "_take", held)
    monkeypatch.setattr(peer_module, "LOCAL_PATH", 0.05)

    # Patching per round keeps every earlier machine alive in monkeypatch's undo list.
    def active():
        assert GrantMachine.now_runs is not None
        return GrantMachine.now_runs

    GrantMachine.base_dir = tmp_path
    for name in "HOME", "USERPROFILE":
        monkeypatch.setenv(name, str(tmp_path))
    monkeypatch.setattr(trust, "_account_home", lambda: None)
    monkeypatch.setattr(trust, "_now", lambda: active().now)
    monkeypatch.setattr(route, "is_local", lambda path: active().local)
    # A busy computer may list no path of a working connection for a while (#634).
    monkeypatch.setattr(route, "local_now", lambda conn: active().local)


TRIALS = settings(
    max_examples=12,
    stateful_step_count=40,
    deadline=None,
    derandomize=True,
    database=None,
    phases=(Phase.generate, Phase.explain),
    suppress_health_check=[HealthCheck.too_slow, HealthCheck.data_too_large],
)


def test_grant_model():
    run_state_machine_as_test(GrantMachine, settings=TRIALS)
    assert GrantMachine.now_runs is None


TWO = (600, 300)
FIXED = {
    "only_the_grant_chosen_for_anywhere_works_away": [
        ("grant", dict(limits=3)),
        ("leave", {}),
        ("offer", {}),
        ("grant", {}),
        ("offer", {}),
    ],
    # After 24 hours a retry names one file, and costs only that. The next one names both.
    "a_retry_of_a_part_makes_no_other_free": [
        ("grant", dict(limits=2)),
        ("offer", dict(offer=Offer((600, 600), breaks=True))),
        ("clock", dict(by="edge")),
        ("offer", dict(offer=Offer((600, 300)))),
        ("offer", dict(offer=Offer(older=1, part="last", breaks=True))),
        ("offer", dict(offer=Offer(older=1, part="all"))),
    ],
    "a_free_retry_when_nothing_is_left": [
        ("grant", dict(limits=1)),
        ("offer", dict(offer=Offer(TWO, breaks=True))),
        ("offer", dict(offer=Offer(TWO))),
        ("offer", dict(offer=Offer(TWO))),
        ("offer", dict(offer=Offer(older=2, part="last"))),
    ],
    "a_person_keeps_what_they_left_out": [
        ("grant", {}),
        ("offer", dict(offer=Offer(TWO, breaks=True))),
        ("pause", {}),
        ("offer", dict(offer=Offer(older=0, part="last", breaks=True))),
        ("go_on", {}),
        ("restart", {}),
        ("offer", dict(offer=Offer(older=0, says="no"))),
    ],
    "no_pairing_brings_a_grant_back": [
        ("grant", {}),
        ("unpair", {}),
        ("bring_back", {}),
        ("offer", {}),
        ("grant", {}),
        ("pair", {}),
        ("offer", {}),
    ],
    "a_clock_set_back_undoes_no_end": [
        ("grant", dict(ends=2 * HOUR)),
        ("offer", {}),
        ("clock", dict(by=23 * HOUR)),
        ("offer", {}),
        *[("clock", dict(by=-HOUR))] * 22,
        ("offer", {}),
    ],
    "the_clock_before_the_last_use_and_a_new_grant": [
        ("grant", dict(limits=1)),
        ("clock", dict(by=HOUR)),
        ("offer", {}),
        ("clock", dict(by=-HOUR)),
        ("offer", {}),
        ("grant", dict(limits=1)),
        ("offer", {}),
        ("offer", {}),
    ],
    "two_at_once": [
        ("grant", dict(limits=1)),
        ("two", {}),
        ("clock", dict(by=25 * HOUR)),
        ("space", dict(free=1600)),
        ("two", dict(second=(600,))),
        ("grant", dict(limits=0)),
        ("space", {}),
        ("clock", dict(by=25 * HOUR)),
        ("two", {}),
    ],
    "each_device_has_its_own_at_once": [
        ("grant", dict(guest=0, limits=0)),
        ("grant", dict(guest=1, limits=0)),
        ("two", dict(guest=0, other=1)),
        ("two", dict(guest=0, other=0)),
    ],
    "a_retry_needs_room_for_every_item": [
        ("offer", dict(offer=Offer(TWO, breaks=True))),
        ("space", dict(free=1600)),
        ("offer", dict(offer=Offer(older=0))),
    ],
    "a_use_given_back_leaves_its_time": [
        ("grant", {}),
        ("clock", dict(by=HOUR)),
        ("offer", dict(offer=Offer(says="no", meanwhile="leave"))),
        ("clock", dict(by=-HOUR)),
        ("offer", {}),
    ],
    "another_folder_at_the_same_path": [
        ("grant", {}),
        ("swap", {}),
        ("offer", {}),
        ("swap_back", {}),
        ("offer", {}),
    ],
    "two_processes_and_one_last_use": [
        ("grant", dict(limits=1)),
        ("offer", {}),
        ("race", {}),
        ("clock", dict(by="edge")),
        ("race", {}),
        ("offer", {}),
    ],
    "a_dead_process_keeps_its_use_and_frees_its_place": [
        ("grant", dict(limits=0)),
        ("away", {}),
        ("offer", {}),
        ("over", dict(by="dies")),
        ("offer", {}),
        ("stopped", {}),
        ("offer", {}),
        ("offer", {}),
    ],
    "an_end_that_passes_undoes_no_revoking": [
        ("grant", dict(ends=2 * HOUR)),
        ("clock", dict(by=23 * HOUR)),
        ("race", dict(race=("offer", "revoke", "grant-"))),
        ("clock", dict(by=-HOUR)),
        ("offer", {}),
    ],
}


@pytest.mark.parametrize("steps", FIXED.values(), ids=FIXED)
def test_fixed_steps(steps):
    """The random run does not always come here."""
    machine = GrantMachine()
    try:
        for name, given in steps:
            machine.step(name, **given)
    finally:
        machine.teardown()


AROUND = [("meanwhile", what) for what in MEANWHILE]
AROUND += [("during", what) for what in ("revoke", "pause", "unpair", "replace", "end", "leave")]


@pytest.mark.parametrize("when, what", AROUND)
def test_it_ends_around_accept(when, what):
    machine = GrantMachine()
    try:
        machine.step("grant", limits=1, ends=2 * HOUR)
        machine.step("offer", offer=Offer(TWO, **{when: what}))
        machine.step("go_on")
        machine.step("offer", offer=Offer(older=0))
        machine.step("offer")
    finally:
        machine.teardown()


@pytest.mark.skipif("GRANT_MODEL_SEED" not in os.environ, reason="nightly long random search")
def test_grant_model_long():
    class Long(GrantMachine):
        pass

    end = time.monotonic() + int(os.environ.get("GRANT_MODEL_SECONDS", "0"))
    for n in itertools.count(int(os.environ["GRANT_MODEL_SEED"])):
        print(f"GRANT_MODEL_SEED={n}", flush=True)
        run_state_machine_as_test(seed(n)(Long), settings=settings(TRIALS, stateful_step_count=60, derandomize=False))
        if time.monotonic() >= end:
            break
