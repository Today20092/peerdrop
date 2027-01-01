"""Model tests for giving and withdrawing permission (v2 §8.2-§8.4).
The rules are in docs/agents/permission-model-rules.md.
"""

import asyncio
import itertools
import os
import shutil
import tempfile
import time
from dataclasses import dataclass, field, replace
from pathlib import Path

import pytest
from hypothesis import HealthCheck, Phase, seed, settings
from hypothesis import strategies as st
from hypothesis.stateful import RuleBasedStateMachine, rule, run_state_machine_as_test
from peerdrop_kit.script import loopback

from peerdrop_py import rules
from peerdrop_py.peer import Peer
from peerdrop_py.v2.pull import fetch
from peerdrop_py.v2.send import push
from second import Second

SIZE = 1000
# What a token is given with. "named" and "first" bind it to one peer.
KINDS = (
    {"max_uses": 1},
    {"max_uses": 2},
    {"max_total_bytes": SIZE},
    {"max_total_bytes": 2 * SIZE + 1},
    {"max_uses": 2, "max_total_bytes": SIZE},
    {"max_uses": 1, "first": True},
    {"max_uses": 2, "named": True},
    {"first": True},
    {},
)


@dataclass
class Token:
    """What the issuer promised, and what is gone of it."""

    number: int
    grant: str
    limits: dict
    link: rules.Link
    holder: str | None
    revoked: bool = False
    expired: bool = False
    spent: set = field(default_factory=set)  # (peer, delivery slot): one use and SIZE bytes each
    ids: dict = field(default_factory=dict)  # slot -> the delivery id that a fetch was given

    @property
    def id(self):
        assert self.link.token
        return rules.token_id(rules.token_secret(self.link.token))


@dataclass
class Waiting:
    """A delivery whose person has not answered. It reserves what it needs."""

    token: Token
    slot: tuple
    answer: asyncio.Future
    task: asyncio.Task


class PermissionMachine(RuleBasedStateMachine):
    base_dir: Path
    second: Second | None = None  # one for all rounds
    # The list never changes, and `step` fits a choice to the state: see test_v2_delivery_model.py.
    WEIGHTS = {
        "issue": 4,
        "use": 10,
        "refuse": 3,
        "wait": 6,
        "say_yes": 4,
        "say_no": 3,
        "hang_up": 3,
        "wrong_operation": 2,
        "revoke": 2,
        "expire": 1,
        "forget": 2,
        "restart": 3,
    }
    CHOICES = tuple(name for name, weight in WEIGHTS.items() for _ in range(weight))

    def __init__(self):
        super().__init__()
        self.trace: list[str] = []
        self.loop = asyncio.new_event_loop()
        self.loop.run_until_complete(self._start())

    async def _start(self):
        self.root = Path(tempfile.mkdtemp(dir=self.base_dir))
        self.tokens: list[Token] = []
        self.waiting: list[Waiting] = []
        self.asked = 0
        self.says: bool | asyncio.Future = True
        self.settling = False
        await self._open()

    async def _open(self):
        self.holders = [await Peer.open(self.root / name) for name in ("a", "b")]
        self.issuer = await Peer.open(self.root / "issuer", True)
        # A person who takes files from strangers: a bad token must not fall back to that.
        self.issuer.inbox, self.issuer.ask = self.root / "inbox", self._person
        self.serving = self.loop.create_task(self.issuer.serve())

    async def _stop(self):
        tasks = [self.serving, *self.issuer.serving]
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        await self.issuer.endpoint.close()
        await asyncio.gather(*(w.task for w in self.waiting), return_exceptions=True)
        self.waiting.clear()
        # The holders too: they would also dial the old port of the issuer, and another program of
        # this computer may have it by now.
        for peer in self.holders:
            await peer.endpoint.close()

    def teardown(self):
        try:
            self.loop.run_until_complete(self._stop())
        finally:
            self.loop.close()
            shutil.rmtree(self.root, ignore_errors=True)

    async def _person(self, _):
        """Answers an offer, for a push at the issuer and for a fetch at the holder."""
        self.asked += 1
        said = self.says
        return said if isinstance(said, bool) else await said

    def _fail(self, rule: str, message: str):
        raise AssertionError(f"{rule}: {message}; steps={self.trace}")

    # --- The model ---

    def _expected(self, token: Token, slot: tuple, operation: str) -> tuple[str | None, str]:
        """Why the issuer must refuse this now, or None, and the rule that says so."""
        holder = self.holders[slot[0]].id
        if token.revoked:
            return "token_invalid", "revoked-stays-revoked"
        if token.grant != operation or token.holder not in (None, holder):
            return "token_invalid", "only-its-holder"
        if token.expired:
            return "token_expired", "limits-hold"
        if token.limits.get("first"):
            token.holder = holder  # the first right proof binds it, whatever comes after
        if slot in token.spent:
            return None, "retry-is-free"
        spent = len(token.spent)
        reserved = sum(w.token is token for w in self.waiting)
        uses = token.limits.get("max_uses", 99)
        fits = token.limits.get("max_total_bytes", 99 * SIZE) // SIZE
        for limit in (uses, fits):
            if spent >= limit:
                return "token_used_up", "limits-hold"
            if spent + reserved >= limit:
                return "busy", "limits-hold"
        return None, "given-back"

    def _check_files(self):
        """Every token's folder holds what was accepted on it, and there is nothing else anywhere."""
        inbox = self.root / "inbox"
        if any(p.is_file() for p in inbox.rglob("*")):
            self._fail("only-its-holder", "a file came in without its token")
        for token in self.tokens:
            if token.grant == "push":
                folder = self.root / f"in-{token.number}"
                files = [p for p in folder.rglob("*") if p.is_file() and rules.PARTIALS not in p.parts]
                here = {p.read_bytes() for p in files}
            else:
                files = self.root.glob(f"out-{token.number}-*/*")
                here = {(p.parent.name, p.read_bytes()) for p in files if p.is_file()}
            saved = {self._saved(token, slot) for slot in token.spent}
            if here - saved:
                self._fail("limits-hold", f"token {token.number} let in more than was accepted")
            if saved - here:
                self._fail("given-back", f"token {token.number} lacks a file that was accepted")

    def _saved(self, token, slot):
        content = self._content(token, slot)
        return content if token.grant == "push" else (self._folder(token, slot).name, content)

    def _content(self, token, slot) -> bytes:
        what = (token.number, *slot) if token.grant == "push" else (token.number,)
        return (repr(what).encode() * SIZE)[:SIZE]

    def _folder(self, token, slot) -> Path:
        return self.root / f"out-{token.number}-{slot[0]}-{slot[1]}"

    # --- The steps ---

    def _issue(self, kind: int, grant: str):
        number, limits = len(self.tokens), KINDS[kind]
        target = self.root / (f"in-{number}" if grant == "push" else f"share-{number}")
        named = self.holders[number % 2].id if limits.get("named") else None
        link = self.issuer.issue(
            grant,
            target,
            max_uses=limits.get("max_uses"),
            max_total_bytes=limits.get("max_total_bytes"),
            peer=named,
            first_peer=limits.get("first", False),
        )
        token = Token(number, grant, limits, link, named)
        if grant == "pull":
            target.write_bytes(self._content(token, (0, 0)))
        self.tokens.append(token)

    async def _attempt(self, token: Token, slot: tuple, operation: str) -> dict:
        """One push or fetch by the holder `slot[0]`, as it reports it."""
        holder = self.holders[slot[0]]
        link = replace(token.link, addrs=loopback(self.issuer.endpoint.addr().direct_addresses()))
        if operation == "push":
            source = self.root / f"source-{token.number}-{slot[0]}-{slot[1]}"
            if not source.exists():  # another time on it would make it another file
                source.write_bytes(self._content(token, slot))
            return await push(holder, link, [source], delivery=f"d{token.number}-{slot[1]}", digests=True)
        out = await fetch(holder, link, self._folder(token, slot), token.ids.get(slot), choose=self._person)
        if any(item["status"] == "saved" for item in out["items"]):
            token.ids[slot] = out["delivery_id"]
        return out

    async def _use(self, token: Token, slot: tuple, operation: str, says):
        """An attempt, whose answer must be the one of the model."""
        refusal, why = self._expected(token, slot, operation)
        if refusal or slot in token.spent:
            says = True  # nobody is asked, unless something is wrong or the issuer forgot the results
        asked, self.says = self.asked, says
        for _ in range(500):
            if isinstance(says, asyncio.Future):
                task = self.loop.create_task(self._attempt(token, slot, operation))
                while self.asked == asked and not task.done():
                    await asyncio.sleep(0)
                if not task.done():
                    self.waiting.append(Waiting(token, slot, says, task))
                    return
                out = await task
            else:
                out = await self._attempt(token, slot, operation)
            # What a broken connection or a refused fetch held is free once the issuer hears of it.
            if not (self.settling and out.get("declined") == "busy" != refusal):
                break
            await asyncio.sleep(0.01)
        self.settling = False
        self._check(token, slot, out, refusal, why, says, asked)

    def _check(self, token, slot, out, refusal, why, says, asked):
        said, statuses = out.get("declined"), [item["status"] for item in out["items"]]
        if refusal:
            if said != refusal:
                self._fail(why, f"expected {refusal}, got {said or out.get('error') or statuses}")
            if self.asked != asked:
                self._fail("only-its-holder", f"a person was asked about an offer that is {refusal}")
        elif says is False:
            if said != "user_declined":
                self._fail("given-back", f"expected user_declined, got {said or out.get('error') or statuses}")
            self.settling = token.grant == "pull"
        elif statuses != ["saved"]:
            self._fail(why, f"an offer that fits was not saved: {said or out.get('error') or statuses}")
        else:
            token.spent.add(slot)

    async def _finish(self, waiting: Waiting, says: bool):
        self.waiting.remove(waiting)
        waiting.answer.set_result(says)
        out = await waiting.task
        # It was let in before anything that came after: only its own person counts now.
        self._check(waiting.token, waiting.slot, out, None, "given-back", says, self.asked)

    async def _act(self, name: str, token: Token, slot: tuple, there: bool):
        operation = token.grant
        if name == "use":
            await self._use(token, slot, operation, True)
        elif name == "refuse":
            await self._use(token, slot, operation, False)
        elif name == "wait":
            await self._use(token, slot, operation, self.loop.create_future())
        elif name in ("say_yes", "say_no"):
            await self._finish(self.waiting[0], name == "say_yes")
        elif name == "hang_up":
            waiting = self.waiting.pop(0)
            waiting.task.cancel()
            await asyncio.gather(waiting.task, return_exceptions=True)
            self.settling = True
        elif name == "wrong_operation":
            await self._use(token, slot, "pull" if operation == "push" else "push", True)
        elif name == "revoke":
            if there:
                PermissionMachine.second = self.second or Second()
                PermissionMachine.second.does(self.root / "issuer", 0, "revoke_token", token.id)
            else:
                self.issuer.revoke(token.id)
            token.revoked = True
            for waiting in [w for w in self.waiting if w.token is token]:
                self.waiting.remove(waiting)
                if not waiting.answer.done():
                    waiting.answer.set_result(True)  # too late
                out = await waiting.task
                if any(item["status"] == "saved" for item in out["items"]):
                    self._fail("revoked-stays-revoked", "an offer that waited was saved")
        elif name == "expire":  # its time is over: as if the clock had moved
            first, *rest = self.issuer.store.read("tokens", token.id)
            self.issuer.store.rewrite("tokens", token.id, [first | {"expires_at": 1}, *rest])
            token.expired = True
        elif name == "forget":  # results are kept for a time only, uses for as long as the token
            shutil.rmtree(self.issuer.store.home / "deliveries", ignore_errors=True)
        elif name == "restart":
            await self._stop()
            await self._open()
        self._check_files()

    def step(self, name: str, token: int, holder: int, delivery: int, kind: int, there=False):
        if name == "issue" or not self.tokens:
            self.trace.append(f"issue {'push' if delivery else 'pull'} {KINDS[kind]}")
            return self._issue(kind, "push" if delivery else "pull")
        on = self.tokens[-1 - token % len(self.tokens)]  # the newest: old ones are used up
        if name in ("say_yes", "say_no", "hang_up") and not self.waiting:
            name = "wait"
        if name == "expire" and on.revoked:
            name = "use"  # there is no record left
        slot = (holder, delivery)
        while any(w.token is on and w.slot == slot for w in self.waiting):
            slot = (holder, slot[1] + 3)  # one attempt at a delivery runs at a time
        self.trace.append(f"{name} token={on.number} slot={slot} there={there}")
        self.loop.run_until_complete(self._in_time(self._act(name, on, slot, there)))

    async def _in_time(self, act):
        try:
            async with asyncio.timeout(15):
                await act
        except TimeoutError:
            self._fail("given-back", "this step never ended")

    @rule(
        name=st.sampled_from(CHOICES),
        token=st.integers(0, 2),
        holder=st.integers(0, 1),
        delivery=st.integers(0, 2),
        kind=st.integers(0, len(KINDS) - 1),
        there=st.booleans(),
    )
    def act(self, name, token, holder, delivery, kind, there):
        self.step(name, token, holder, delivery, kind, there)


TRIALS = settings(
    max_examples=25,
    stateful_step_count=20,
    deadline=None,
    derandomize=True,
    database=None,
    phases=(Phase.generate, Phase.explain),
    suppress_health_check=[HealthCheck.too_slow, HealthCheck.data_too_large],
)


def test_permission_model(tmp_path):
    PermissionMachine.base_dir = tmp_path
    run_state_machine_as_test(PermissionMachine, settings=TRIALS)


@pytest.mark.parametrize("kind", [0, 2])
@pytest.mark.parametrize("push", [0, 1])
def test_a_refusal_gives_back_what_it_held(tmp_path, kind, push):
    """The random run above does not always come here."""
    PermissionMachine.base_dir = tmp_path
    machine = PermissionMachine()
    try:
        machine.step("issue", 0, 0, push, kind)
        machine.step("refuse", 0, 0, 0, 0)
        machine.step("use", 0, 0, 1, 0)
    finally:
        machine.teardown()


@pytest.mark.parametrize("push", [0, 1])
def test_another_process_revokes(tmp_path, push):
    """Before an attempt, and while a person still thinks."""
    PermissionMachine.base_dir = tmp_path
    machine = PermissionMachine()
    try:
        machine.step("issue", 0, 0, push, 8)
        machine.step("use", 0, 0, 0, 0)
        machine.step("wait", 0, 0, 1, 0)
        machine.step("revoke", 0, 0, 0, 0, there=True)
        machine.step("use", 0, 0, 0, 0)
        machine.step("use", 0, 0, 2, 0)
    finally:
        machine.teardown()


@pytest.mark.skipif("PERMISSION_MODEL_SEED" not in os.environ, reason="nightly long random search")
def test_permission_model_long(tmp_path):
    class Long(PermissionMachine):
        pass

    PermissionMachine.base_dir = tmp_path
    end = time.monotonic() + int(os.environ.get("PERMISSION_MODEL_SECONDS", "0"))
    for n in itertools.count(int(os.environ["PERMISSION_MODEL_SEED"])):
        print(f"PERMISSION_MODEL_SEED={n}", flush=True)
        run_state_machine_as_test(seed(n)(Long), settings=settings(TRIALS, stateful_step_count=50, derandomize=False))
        if time.monotonic() >= end:
            break
