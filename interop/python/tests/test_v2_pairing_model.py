"""Model tests for pairing (v2 §11.2-§11.3). The rules are in docs/agents/pairing-model-rules.md."""

import asyncio
import hashlib
import itertools
import os
import queue
import secrets
import shutil
import tempfile
import time
from contextlib import suppress
from dataclasses import dataclass, field, replace
from pathlib import Path

import pytest
from hypothesis import HealthCheck, Phase, seed, settings
from hypothesis import strategies as st
from hypothesis.stateful import RuleBasedStateMachine, rule, run_state_machine_as_test
from nacl import bindings as curve
from peerdrop_kit.script import loopback

from peerdrop_py.rules import Declined, Lost
from peerdrop_py.v2 import capability, pake
from peerdrop_py.v2.code import WORDS, Code
from peerdrop_py.v2.negotiated import Unsupported
from peerdrop_py.v2.pair import pair, probe
from peerdrop_py.v2.pull import fetch
from peerdrop_py.v2.send import push
from peerdrop_py.v2.trust import KeyChanged
from second import Second
from test_v2_pair import Device, until

NAMES = ("Desk", "Laptop", "Phone")
GUESSES = 3
# Who starts and with whom: mostly the two others with the first, so that things meet.
PAIRS = ((1, 0), (1, 0), (1, 0), (2, 0), (2, 0), (0, 1), (2, 1))


@dataclass
class Shown:
    """A code that a device made, and what is left of it."""

    code: Code
    guesses: int = 0
    over: bool = False


@dataclass
class Known:
    """What one device must know, and what it must have stored."""

    device: Device
    opened: str | None = None  # how it lets others pair: "qr" or "code"
    shown: list[Shown] = field(default_factory=list)
    tried: dict[str, int] = field(default_factory=dict)  # by code, as this device typed it
    trusts: dict[str, str] = field(default_factory=dict)  # id -> label
    out: set[str] = field(default_factory=set)  # unpaired, or replaced


@dataclass(frozen=True)
class People:
    """What the two people do in one pairing: `ours` started it."""

    ours: str
    theirs: str
    our_label: str | None
    their_label: str | None


class PairingMachine(RuleBasedStateMachine):
    base_dir: Path
    second: Second | None = None  # a process beside one of the devices, on its store; one for all rounds
    # The list never changes, and `step` fits a choice to the state: see test_v2_delivery_model.py.
    WEIGHTS = {
        "pair_qr": 8,
        "pair_code": 8,
        "wrong_code": 5,
        "open_code": 2,
        "expire": 2,
        "close": 1,
        "offer": 5,
        "fetch": 4,
        "probe": 4,
        "token": 2,
        "unpair": 4,
        "new_key": 3,
        "restart": 2,
    }
    CHOICES = tuple(name for name, weight in WEIGHTS.items() for _ in range(weight))

    def __init__(self):
        super().__init__()
        self.trace: list[str] = []
        self.loop = asyncio.new_event_loop()
        self.root = Path(tempfile.mkdtemp(dir=self.base_dir))
        self.made = 0
        self.known: list[Known] = []
        self.there = False  # who unpairs: the device, or the process beside it
        self.race: str | None = None  # what the process beside the other device tries during a pairing
        self.says: bool | None = None  # and whether that may work
        self.loop.run_until_complete(self._start())

    async def _start(self):
        self.known = [Known(await self._device(name)) for name in NAMES]

    async def _device(self, name) -> Device:
        self.made += 1
        return self._shares(await Device(name, self.root / str(self.made)).start())

    @staticmethod
    def _shares(device: Device) -> Device:
        """It shares a file with everyone that it did not unpair."""
        device.peer.shared = device.home / "shared.txt"
        device.peer.shared.write_text("shared")
        return device

    def teardown(self):
        async def close():
            for known in self.known:
                await known.device.stop()

        try:
            self.loop.run_until_complete(close())
        finally:
            self.loop.close()
            shutil.rmtree(self.root, ignore_errors=True)

    def _fail(self, rule: str, message: str):
        raise AssertionError(f"{rule}: {message}; steps={self.trace}")

    # --- The process beside a device ---

    def _second(self) -> Second:
        PairingMachine.second = self.second or Second()
        return PairingMachine.second

    def _beside(self, to: Known, code: Code | None, me: str):
        """Between a check of `to` and its write, the process beside it tries the same. It has to wait."""
        trust, home = to.device.peer.trust, to.device.home / "home"
        records, start = (to.device.peer.codes, "slot-") if self.race == "guess" else (trust, me)
        what = ("guess", code.slot) if self.race == "guess" and code else None
        write, told = records._write, []

        def slow(name, record):
            if name.startswith(start) and not told and self.says is not None:
                told.append(name)
                act, *args = what or ("pin", secrets.token_hex(32), to.trusts[me].upper())
                self._second().tell(home, 0, str(act), *args)
                with suppress(queue.Empty):
                    told.append(self._second().says(0.05))
            write(name, record)

        def done():
            del records._write
            if not told and what:  # nothing was counted: it comes after
                told.extend((what, self._second().does(home, 0, *what)))
            elif len(told) == 1:
                told.append(self._second().says())
            # The right code may be used up before the other process has its turn.
            used = what and any(shown.over for shown in to.shown if shown.code.slot == what[1])
            if told and told[1] != self.says and not (used and self.says):
                rule = "code-opens-once" if what else "one-name-one-key"
                self._fail(rule, f"the process beside {to.device.name}: {self.race} is {told[1]}, not {self.says}")

        records._write = slow
        return done

    # --- The model ---

    @staticmethod
    def _named(on: Known, label: str, id: str) -> str | None:
        """The other paired peer that has this label."""
        return next((p for p, has in on.trusts.items() if has.lower() == label.lower() and p != id), None)

    def _pinned(self, on: Known, id: str, name: str, label: str | None, replaces: str | None) -> bool:
        """Whether `on` may store `id` now that its person said yes, and stores it."""
        label = label or on.trusts.get(id) or name
        if other := self._named(on, label, id):
            if replaces != other:
                return False
            del on.trusts[other]
            on.out.add(other)
        on.trusts[id] = label
        on.out.discard(id)
        return True

    def _met(self, one: Known, to: Known, code: Code) -> str | None:
        """Why the exchange with `code` must fail, or None. Counts it on both sides."""
        if one.tried.get(code.text, 0) >= GUESSES:
            return "tried enough"
        one.tried[code.text] = one.tried.get(code.text, 0) + 1
        shown = next((s for s in reversed(to.shown) if s.code.slot == code.slot), None)
        if not shown or shown.over or shown.guesses >= GUESSES:
            return "unauthorized"
        shown.guesses += 1
        self._guessed(shown)
        if shown.code.text != code.text:
            return "unauthorized"
        shown.over, one.tried[code.text] = True, GUESSES
        return None

    def _guessed(self, shown: Shown | None):
        """The process beside the device counts a guess at the same code, if one is left."""
        if self.race == "guess" and self.says is None:
            self.says = bool(shown and not shown.over and shown.guesses < GUESSES)
            if shown and self.says:
                shown.guesses += 1

    def _check_stores(self):
        for known in self.known:
            stored = known.device.peer.trust.peers()
            trusts = {r["peer"]: r["label"] for r in stored if r["trust"] == "paired"}
            if trusts != known.trusts:
                want, got = sorted(known.trusts.values()), sorted(trusts.values())
                self._fail("both-say-yes", f"{known.device.name} trusts {got}, not {want}")
            if {r["peer"] for r in stored if r["trust"] == "revoked"} != known.out:
                self._fail("unpaired-stays-out", f"{known.device.name} forgot whom it unpaired")

    # --- The steps ---

    def _link(self, to: Known):
        link = to.device.link
        return replace(link, addrs=loopback(to.device.peer.endpoint.addr().direct_addresses()))

    async def _pair(self, one: Known, to: Known, code: Code | None, people: People):
        """One pairing that `one` starts. It must end as the model says, and ask whom it says."""
        me, them = one.device.peer.id, to.device.peer.id
        numbers, asked = [], len(to.device.requests)
        replaces = {"ours": None, "theirs": None}
        if people.ours == "replace":
            replaces["ours"] = self._named(one, people.our_label or one.trusts.get(them) or to.device.name, them)
        warned = self._named(to, one.device.name, me)
        if people.theirs == "replace":
            replaces["theirs"] = warned  # only the one that the question named

        # What must happen, in this order.
        rule, reaches = "both-say-yes", False
        if not to.opened:
            end, rule = "unsupported", "code-opens-once"
        elif code and (end := self._met(one, to, code)):
            rule = "code-opens-once"
        elif people.ours == "no":
            end = "user_declined"
        elif not code and to.opened == "code":
            end, rule = "unauthorized", "code-opens-once"
        else:
            reaches, name = True, one.device.name
            if people.theirs == "no":
                end = "user_declined"
            elif people.theirs == "hang_up":
                end = "hung up"
            elif not self._pinned(to, me, name, people.their_label, replaces["theirs"]):
                end, rule = "unauthorized", "one-name-one-key"
            elif not self._pinned(one, them, to.device.name, people.our_label, replaces["ours"]):
                end, rule = "key_changed", "one-name-one-key"
            else:
                end = "paired"

        if self.race == "guess" and code:
            self._guessed(next((s for s in reversed(to.shown) if s.code.slot == code.slot), None))
        elif self.race == "pin" and end in ("paired", "key_changed"):
            self.says = False  # this label is taken by then
        done = self._beside(to, code, me) if self.says is not None else None
        said = {"label": people.their_label, "replace": bool(replaces["theirs"])}
        to.device.answers[me] = {"no": None, "hang_up": "waits"}.get(people.theirs, said)

        async def confirm(number, _):
            numbers.append(number)
            return None if people.ours == "no" else {"label": people.our_label, "replace": replaces["ours"]}

        pairing = asyncio.create_task(pair(one.device.peer, self._link(to), confirm, code))
        if end == "hung up":
            await until(lambda: len(to.device.requests) > asked or pairing.done())
            if not pairing.done():
                pairing.cancel()
        try:
            await pairing
            got = "paired"
        except asyncio.CancelledError:
            got = "hung up"
        except Declined as e:
            got = e.reason
        except KeyChanged:
            got = "key_changed"
        except Unsupported:
            got = "unsupported"
        except Lost:
            got = "a lost connection"
        except ValueError:
            got = "tried enough"
        if done:
            done()
        self.race = self.says = None
        if got != end:
            self._fail(rule, f"a pairing ended with {got}, not {end}")
        requests = to.device.requests[asked:]
        if len(requests) != reaches:
            self._fail("both-say-yes", f"{len(requests)} questions, not {int(reaches)}")
        if requests:
            shown = requests[0]["key_changed"]
            if (shown and shown["peer"]) != warned:
                self._fail("one-name-one-key", "the question does not name the device that has this name")
            if [requests[0]["number"]] != numbers or bool(code) != bool(numbers[0]):
                self._fail("both-say-yes", "the two people see different numbers")

    def _open_code(self, to: Known):
        to.shown.append(Shown(to.device.peer.codes.open(capability.X_PAKE_PAIR, 600)))
        self._open(to, "code")

    @staticmethod
    def _wrong(code: Code, n: int) -> Code:
        slot, first, *rest = code.text.split("-")
        other = WORDS[(WORDS.index(first) + 1 + n) % len(WORDS)]
        return Code(code.slot, "-".join([slot, other, *rest]))

    @staticmethod
    def _open(to: Known, how: str | None):
        to.opened = to.device.peer.pairing = how

    def _unpair(self, at: Known, whom: Known) -> bool:
        """`at` unpairs `whom`. Whether it was paired."""
        id = whom.device.peer.id
        was = bool(at.trusts.pop(id, None))
        if was:
            at.out.add(id)
        if self.there:
            did = self._second().does(at.device.home / "home", 0, "unpair", id)
        else:
            did = at.device.peer.trust.unpair(id)
        if did != was:
            self._fail("unpaired-stays-out", "unpairing says the wrong thing")
        return was

    async def _fetch(self, one: Known, to: Known, yes: bool, unpairs: str | None):
        """`one` takes the file that `to` shares, and someone may unpair the other before the yes."""
        may, stops = one.device.peer.id not in to.out, []

        async def choose(_):
            if unpairs:
                await asyncio.sleep(0.01)  # the watch on the pairing has looked, and sleeps
                stops.append(self._unpair(*((one, to) if unpairs == "starter" else (to, one))))
            return yes

        into = one.device.home / f"fetched-{len(self.trace)}"
        # Otherwise it is hidden from those that it never met.
        to.device.peer.contacts_only = False
        out = await fetch(one.device.peer, self._link(to), into, choose=choose)
        to.device.peer.contacts_only = True
        saved = [f for f in into.glob("*") if f.is_file()]
        if bool(saved) != (may and yes and not any(stops)) or (not may and out.get("declined") != "unauthorized"):
            self._fail("unpaired-stays-out", f"a fetch, may={may} stops={stops}, saved {len(saved)}: {out}")

    async def _late_yes(self, one: Known, to: Known, unpairs: str):
        """The person of `to` says yes to an offer just after someone unpaired the other."""
        device, stops = to.device, []

        async def ask(_):
            await asyncio.sleep(0.01)  # the watch on the pairing has looked, and sleeps
            stops.append(self._unpair(*((one, to) if unpairs == "starter" else (to, one))))
            return True

        before, device.peer.ask = len(device.files()), ask
        out = await push(one.device.peer, self._link(to), text=f"hello {len(self.trace)}")
        device.peer.ask = device._ask
        got = out.get("declined") or out["items"][0]["status"]
        want = "saved" if not stops[0] else "cancelled" if unpairs == "starter" else "unauthorized"
        if got != want or len(device.files()) - before != (want == "saved"):
            self._fail("unpaired-stays-out", f"a yes after the unpairing ended with {got}, not {want}")

    async def _offer(self, one: Known, to: Known, says: str, link=None):
        device, asked = to.device, len(to.device.asked)
        device.to_offers, paired = says, one.device.peer.id in to.trusts
        out = await push(one.device.peer, link or self._link(to), text=f"hello {len(self.trace)}")
        got = out.get("declined") or out["items"][0]["status"]
        if link:
            if got != "saved":
                self._fail("pairing-is-only-that", f"a token no longer lets its holder in: {got}")
        elif not paired:
            if got != "unauthorized" or len(device.asked) != asked:
                self._fail("unpaired-stays-out", f"an offer of a peer that is not paired ended with {got}")
        elif got != ("saved" if says == "yes" else "user_declined") or len(device.asked) != asked + 1:
            self._fail("pairing-is-only-that", f"an offer of a paired peer ended with {got}, person: {says}")

    async def _act(
        self, name: str, one: Known, to: Known, people: People, opens: bool, older: int, unpairs: str | None
    ):
        device = to.device
        if name == "pair_qr":
            if opens:
                self._open(to, "qr")
            await self._pair(one, to, None, people)
        elif name in ("pair_code", "wrong_code"):
            if not to.shown or (opens and older and to.shown[-1].over):
                self._open_code(to)
            elif opens and not to.opened:
                self._open(to, "code")
            code = to.shown[-1 - older % len(to.shown)].code
            if name == "pair_code":
                await self._pair(one, to, code, people)
            else:
                for n in (0, 1, 0) if opens else (0,):
                    await self._pair(one, to, self._wrong(code, n), people)
        elif name == "open_code":
            self._open_code(to)
        elif name == "expire":  # as if the clock had moved
            if to.shown:
                slot = f"slot-{to.shown[-1].code.slot}"
                device.peer.codes._write(slot, device.peer.codes._read(slot) | {"expires": 1})
                to.shown[-1].over = True
        elif name == "close":
            self._open(to, None)
        elif name == "offer" and unpairs and one.device.peer.id in to.trusts:
            await self._late_yes(one, to, unpairs)
        elif name == "offer":
            await self._offer(one, to, "no" if people.theirs == "no" else "yes")
        elif name == "fetch":
            await self._fetch(one, to, bool(unpairs) or people.ours != "no", unpairs)
        elif name == "probe":
            found = await probe(one.device.peer, self._link(to))
            if (found and found["device_name"]) != (device.name if one.device.peer.id in to.trusts else None):
                self._fail("unpaired-stays-out", f"a probe found {found}")
        elif name == "token":
            link = device.peer.issue("push", device.home / "in" / "by-token")
            addrs = loopback(device.peer.endpoint.addr().direct_addresses())
            await self._offer(one, to, "yes", replace(link, addrs=addrs))
        elif name == "unpair":
            self._unpair(to, one)
        elif name == "new_key":  # set up anew: the same name, and nothing else of it
            await device.stop()
            self.known[self.known.index(to)] = Known(await self._device(device.name))
        elif name == "restart":
            # All three: a device that ran on would also dial the old port of the others, and another
            # program of this computer may have it by now (#469).
            for known in self.known:
                await known.device.stop()
            for known in self.known:
                self._shares(await known.device.start())
                known.opened = None  # its screen is gone
        self._check_stores()

    def step(self, name: str, pair: tuple, people: People, opens: bool, older: int, unpairs: str | None = None,
             there=False, race: str | None = None):  # fmt: skip
        self.there, self.race, self.says = there, race, None
        one, to = pair
        self.trace.append(
            f"{name} {NAMES[one]}->{NAMES[to]} {people} opens={opens} older={older} unpairs={unpairs} there={there} {race}"
        )
        act = self._act(name, self.known[one], self.known[to], people, opens, older, unpairs)
        self.loop.run_until_complete(self._in_time(act))

    async def _in_time(self, act):
        try:
            async with asyncio.timeout(20):
                await act
        except TimeoutError:
            self._fail("both-say-yes", "this step never ended")

    @rule(
        name=st.sampled_from(CHOICES),
        pair=st.sampled_from(PAIRS),
        people=st.builds(
            People,
            ours=st.sampled_from(("yes", "yes", "yes", "replace", "no")),
            theirs=st.sampled_from(("yes", "yes", "yes", "replace", "no", "hang_up")),
            our_label=st.sampled_from((None, None, "phone")),
            their_label=st.sampled_from((None, None, "phone")),
        ),
        opens=st.sampled_from((True, True, False)),
        older=st.sampled_from((0, 0, 1)),
        unpairs=st.sampled_from((None, None, "starter", "other")),
        there=st.booleans(),
        race=st.sampled_from((None, None, "guess", "pin")),
    )
    def act(self, name, pair, people, opens, older, unpairs, there, race):
        self.step(name, pair, people, opens, older, unpairs, there, race)


TRIALS = settings(
    max_examples=12,
    stateful_step_count=30,
    deadline=None,
    derandomize=True,
    database=None,
    phases=(Phase.generate, Phase.explain),
    suppress_health_check=[HealthCheck.too_slow, HealthCheck.data_too_large],
)


@pytest.fixture(autouse=True)
def quick_password(monkeypatch):
    """scrypt takes half a second for each guess, by design. spake2-v2.json has its values."""

    def quick(extension: str, code: str) -> bytes:
        return curve.crypto_core_ed25519_scalar_reduce(hashlib.sha512(f"{extension} {code}".encode()).digest())

    monkeypatch.setattr(pake, "password", quick)


def test_pairing_model(tmp_path):
    PairingMachine.base_dir = tmp_path
    run_state_machine_as_test(PairingMachine, settings=TRIALS)


YES = People("yes", "yes", None, None)
FIXED = {
    # The question names the old laptop, and the label is the phone's.
    "a_yes_replaces_only_the_device_that_was_shown": [
        ("pair_qr", (1, 0), YES),
        ("pair_qr", (2, 0), YES),
        ("new_key", (0, 1), YES),
        ("pair_qr", (1, 0), People("yes", "replace", None, "phone")),
        ("pair_qr", (1, 0), People("yes", "replace", None, None)),
    ],
    "three_guesses_also_after_a_restart": [
        ("open_code", (1, 0), YES),
        ("wrong_code", (1, 0), YES),
        ("restart", (1, 0), YES),
        ("pair_code", (2, 0), YES),
    ],
    "a_joiner_remembers_its_tries_after_a_restart": [
        ("open_code", (1, 0), YES),
        ("pair_code", (1, 0), YES),
        ("restart", (0, 1), YES),
        ("pair_code", (1, 0), YES),
    ],
    "an_unpaired_peer_stays_out": [
        ("pair_qr", (1, 0), YES),
        ("unpair", (1, 0), YES),
        ("unpair", (1, 0), YES),
        ("probe", (1, 0), YES),
        ("restart", (1, 0), YES),
        ("offer", (1, 0), YES),
        ("token", (1, 0), YES),
        ("pair_qr", (1, 0), YES),
        ("offer", (1, 0), YES),
    ],
    "a_code_ends_with_its_time": [
        ("open_code", (1, 0), YES),
        ("expire", (1, 0), YES),
        ("pair_code", (1, 0), YES),
    ],
}


@pytest.mark.parametrize("steps", FIXED.values(), ids=FIXED)
def test_fixed_steps(tmp_path, steps):
    """The random run does not always come here."""
    PairingMachine.base_dir = tmp_path
    machine = PairingMachine()
    try:
        for name, pair_, people in steps:
            machine.step(name, pair_, people, True, 0)
    finally:
        machine.teardown()


@pytest.mark.parametrize("name", ["offer", "fetch"])
@pytest.mark.parametrize("unpairs", ["starter", "other"])
def test_unpaired_while_the_person_thinks(tmp_path, name, unpairs):
    PairingMachine.base_dir = tmp_path
    machine = PairingMachine()
    try:
        machine.step("pair_qr", (1, 0), YES, True, 0)
        machine.step(name, (1, 0), YES, True, 0, unpairs)
        machine.step(name, (1, 0), YES, True, 0)
    finally:
        machine.teardown()


@pytest.mark.skipif("PAIRING_MODEL_SEED" not in os.environ, reason="nightly long random search")
def test_pairing_model_long(tmp_path):
    class Long(PairingMachine):
        pass

    PairingMachine.base_dir = tmp_path
    end = time.monotonic() + int(os.environ.get("PAIRING_MODEL_SECONDS", "0"))
    for n in itertools.count(int(os.environ["PAIRING_MODEL_SEED"])):
        print(f"PAIRING_MODEL_SEED={n}", flush=True)
        run_state_machine_as_test(seed(n)(Long), settings=settings(TRIALS, stateful_step_count=50, derandomize=False))
        if time.monotonic() >= end:
            break
