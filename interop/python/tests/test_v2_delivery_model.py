"""Model tests for resuming a delivery (v2 §9.3-§9.5).
The rules are in docs/agents/delivery-model-rules.md.
"""

import asyncio
import itertools
import os
import secrets
import shutil
import tempfile
import time
from pathlib import Path

import pytest
from hypothesis import HealthCheck, Phase, seed, settings
from hypothesis import strategies as st
from hypothesis.stateful import RuleBasedStateMachine, rule, run_state_machine_as_test

from peerdrop_py import rules
from peerdrop_py.peer import Peer
from peerdrop_py.v2 import send
from peerdrop_kit.script import loopback


DELIVERY = "d"
ITEM = "1"
SIZE = 2 * 1024 * 1024
CUT_LIMIT = 256 * 1024
BASE_MTIME_NS = 1_800_000_000_000_000_000
BASE_ATIME_NS = 1_800_000_000_000_000_000


def pattern(tag: int) -> bytes:
    head = bytes((tag * 53 + n * 17) % 251 for n in range(256))
    return head * (SIZE // 256)


class ResumeMachine(RuleBasedStateMachine):
    base_dir: Path
    all_sent = False
    # The list never changes. How far a real transfer got differs from run to run, and Hypothesis
    # needs the same choices when it repeats a run, so `step` fits the choice to the state.
    WEIGHTS = {
        "send": 8,
        "retry_digests": 2,
        "cut_at": 8,
        "stop_sender_at": 6,
        "stop_receiver_at": 5,
        "restart_receiver": 3,
        "restart_sender": 3,
        "lose_receipt": 4,
        "timeout": 8,
        "change_file": 4,
        "change_same_meta": 4,
        "stranger_send": 5,
        "stranger_check": 4,
        "refuse": 5,
        "cancel_item": 5,
        "check": 3,
        "send_beside": 5,
        "send_to_both": 4,
    }
    CHOICES = tuple(name for name, weight in WEIGHTS.items() for _ in range(weight))

    def __init__(self):
        super().__init__()
        self.trace: list[str] = []
        self.loop = asyncio.new_event_loop()
        self.loop.run_until_complete(self._start())

    async def _start(self):
        self.root = Path(tempfile.mkdtemp(dir=self.base_dir))
        self.src = self.root / "src" / "big"
        self.src.parent.mkdir()
        self.stranger_src = self.root / "other" / "big"
        self.stranger_src.parent.mkdir()
        self.recv_home = self.root / "receiver"
        self.sender_home = self.root / "sender"
        self.stranger_home = self.root / "stranger"
        self.inbox = self.root / "in"
        self.version = 0
        self.mtime_ns = BASE_MTIME_NS
        self.content = pattern(0)
        self.stranger_content = pattern(250)  # no version of the main file gets this far
        self._write_source(self.content, self.mtime_ns)
        self.stranger_src.write_bytes(self.stranger_content)
        os.utime(self.stranger_src, ns=(BASE_ATIME_NS, BASE_MTIME_NS))
        self.allow = True
        self.ask_wait = None
        self.asked = 0
        self.saved_delivery = False
        self.saved_meta = None
        self.saved_snapshot = None
        self.cancelled_delivery = False
        self.forgotten = False
        self.stranger_saved = False
        self.receiver = None
        self.serving = None
        self.sender = await Peer.open(self.sender_home, False)
        self.stranger = await Peer.open(self.stranger_home, False)
        await self._open_receiver()

    async def _open_receiver(self):
        self.receiver = await Peer.open(self.recv_home, True)
        self.receiver.inbox, self.receiver.ask = self.inbox, self._ask
        self.serving = self.loop.create_task(self.receiver.serve())
        self.link = rules.Link(
            self.receiver.id, "push", [], loopback(self.receiver.endpoint.addr().direct_addresses()), None
        )

    async def _beside(self, both: bool):
        """This delivery goes to another process, or the other peer sends there meanwhile. It is a peer
        of its own on the same store and inbox, with a key that says which of the two a link means.

        shortcut: the same delivery never goes to both at once. Nothing promises that it works."""
        port = self.recv_home / "port"
        kept = port.read_text()
        beside = await Peer.open(self.recv_home, True, throwaway=secrets.token_bytes(32))
        port.write_text(kept)
        beside.inbox, beside.ask = self.inbox, self._ask
        serving = self.loop.create_task(beside.serve())
        here = self.link
        there = rules.Link(beside.id, "push", [], loopback(beside.endpoint.addr().direct_addresses()), None)
        try:
            if not both:
                self.link = there
                await self._push(self.sender, self.src, DELIVERY, self.content)
                return
            before, was_saved = self._files(), self.stranger_saved
            other = send.push(self.stranger, there, [self.stranger_src], delivery=DELIVERY)
            ours, theirs = await asyncio.gather(self._push(self.sender, self.src, DELIVERY, self.content), other)
            if [item.get("status") for item in theirs.get("items", ())] != ["saved"]:
                self._fail("no-inheritance", f"the other peer's own file did not arrive: {theirs}")
            self.stranger_saved = True
            new = [data for name, data in self._files().items() if name not in before]
            if not was_saved and self.stranger_content in new:
                new.remove(self.stranger_content)
            elif not was_saved:
                self._fail("no-inheritance", "the other peer's file is not there")
            # A receipt that was lost allows a second copy (#382), but not two and nothing else.
            saved = any(item.get("status") == "saved" for item in ours["items"])
            if new not in ([], [self.content]) or (saved and self.content not in self._files().values()):
                self._fail("complete-is-intact", f"beside another process {len(new)} files came in, saved={saved}")
        finally:
            self.link = here
            await beside.endpoint.close()
            serving.cancel()
            await asyncio.gather(serving, *beside.serving, return_exceptions=True)

    async def _drop_receiver(self, abrupt: bool):
        receiver = self.receiver
        if receiver is None:
            return
        if abrupt and self.serving:
            tasks = [self.serving, *receiver.serving]
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
        await receiver.endpoint.close()
        if self.serving:
            self.serving.cancel()
            await asyncio.gather(self.serving, *list(receiver.serving), return_exceptions=True)
        self.receiver = None
        self.serving = None

    async def _restart_sender(self):
        if self.sender is not None:
            await self.sender.endpoint.close()
        self.sender = await Peer.open(self.sender_home, False)

    async def _close(self):
        try:
            await self._drop_receiver(True)
            for peer in (self.sender, self.stranger):
                if peer is not None:
                    await peer.endpoint.close()
        finally:
            shutil.rmtree(self.root, ignore_errors=True)

    def teardown(self):
        try:
            self.loop.run_until_complete(self._close())
        finally:
            self.loop.close()

    async def _ask(self, offer):
        self.asked += 1
        gate = self.ask_wait
        if gate is not None:
            await gate.wait()
        return self.allow

    def _write_source(self, data: bytes, mtime_ns: int):
        self.src.write_bytes(data)
        os.utime(self.src, ns=(BASE_ATIME_NS, mtime_ns))

    def _meta(self):
        return (SIZE, self.mtime_ns)

    def _files(self) -> dict[str, bytes]:
        out = {}
        if not self.inbox.exists():
            return out
        for file in sorted(self.inbox.rglob("*")):
            if file.is_file() and rules.PARTIALS not in file.parts:
                try:
                    out[file.relative_to(self.inbox).as_posix()] = file.read_bytes()
                except OSError:
                    pass
        return out

    def _partial_bytes(self) -> int:
        folder = self.inbox / rules.PARTIALS
        total = 0
        if folder.is_dir():
            for file in folder.rglob("*"):
                if file.is_file() and file.suffix != ".tree":
                    try:
                        total += file.stat().st_size
                    except OSError:
                        pass
        return total

    def _fail(self, rule: str, message: str):
        raise AssertionError(f"{rule}: {message}; steps={self.trace}")

    def _check_report(self, report, expected, before_files, before_partial, interrupted_early=False, digests=False):
        files = self._files()
        contents = list(files.values())
        items = [i for i in report.get("items", ()) if i]
        # complete-is-intact
        for item in items:
            if item.get("status") in ("saved", "received"):
                if expected not in contents:
                    self._fail("complete-is-intact", f"{expected[:8].hex()} is not saved at the receiver")
        # true-claims: a cut before the whole file left must not claim sent or saved
        if interrupted_early:
            for item in items:
                if item.get("status") in ("saved", "received", "unconfirmed"):
                    self._fail("true-claims", f"reported {item.get('status')} after a cut before the whole file")
        # copy-asks-first: a saved item offered again without blake3 must be proved first
        if (
            self.saved_delivery
            and self._meta() == self.saved_meta
            and not digests
            and not report.get("declined")
            and not report.get("error")
            and any(i.get("status") == "saved" for i in items)
        ):
            if report.get("resumed", {}).get(ITEM) != SIZE:
                self._fail("copy-asks-first", "a saved file was trusted without asking for its proof")
        if self.forgotten and any(i.get("status") in ("saved", "received") for i in items):
            if report.get("resumed", {}).get(ITEM, 0):
                self._fail("no-inheritance", "a forgotten delivery resumed its old partial file")
        if self.cancelled_delivery:
            for item in items:
                if item.get("status") in ("saved", "received"):
                    self._fail("stop-stays-stopped", f"a cancelled delivery reported {item.get('status')}")
            if set(files) != set(before_files):
                self._fail("stop-stays-stopped", "a cancelled delivery saved a file")
        # no-inheritance for a changed file: it is refused, and what was saved stays
        if any(files.get(name) != data for name, data in before_files.items()):
            self._fail("no-inheritance", "a saved file was changed or removed")
        if expected != self.saved_snapshot and self.saved_delivery:
            if any(i.get("status") in ("saved", "received") for i in items):
                self._fail("no-inheritance", "a changed file was reported as saved")
        return files

    def _after(self, report, expected, before_files, before_partial, interrupted_early=False, digests=False):
        files = self._check_report(report, expected, before_files, before_partial, interrupted_early, digests)
        items = report.get("items", ())
        saved = any(i.get("status") in ("saved", "received") for i in items)
        cancelled = any(i.get("status") == "cancelled" for i in items)
        if saved and not self.saved_delivery:
            self.saved_delivery = True
            self.saved_meta = self._meta()
            self.saved_snapshot = expected
        self.forgotten = False
        if cancelled:
            self.cancelled_delivery = True
        if report.get("declined") == "user_declined":
            if self._files() != before_files or self._partial_bytes() != before_partial:
                self._fail("stop-stays-stopped", "a refused offer left files or bytes")
        return files

    async def _push(self, peer, source, delivery, expected, *, digests=False):
        before_files = self._files()
        before_partial = self._partial_bytes()
        report = await send.push(peer, self.link, [source], delivery=delivery, digests=digests)
        self._after(report, expected, before_files, before_partial, digests=digests)
        return report

    async def _interrupt(self, kind: str, threshold: int):
        receiver = self.receiver
        assert receiver is not None
        before_files = self._files()
        before_partial = self._partial_bytes()
        ResumeMachine.all_sent = False
        task = self.loop.create_task(send.push(self.sender, self.link, [self.src], delivery=DELIVERY))
        while self._partial_bytes() < before_partial + threshold and not task.done():
            await asyncio.sleep(0)
        interrupted = not task.done()
        report = None
        if kind == "cut":
            if interrupted:
                await receiver.endpoint.close()
                report = await task
                await self._drop_receiver(abrupt=False)
            else:
                report = task.result()
        elif kind == "stop_receiver":
            if interrupted:
                await self._drop_receiver(abrupt=True)
                report = await task
            else:
                report = task.result()
        else:  # stop_sender
            if interrupted:
                task.cancel()
                try:
                    await task
                except asyncio.CancelledError:
                    pass
                await self._restart_sender()
            else:
                report = task.result()
        if report is not None:
            early = interrupted and not self.all_sent
            self._after(report, self.content, before_files, before_partial, interrupted_early=early)
        else:
            self.forgotten = False  # this attempt is remembered, with its own partial file
            files = self._files()
            if self.cancelled_delivery and set(files) != set(before_files):
                self._fail("stop-stays-stopped", "a cancelled delivery saved a file")

    async def _timeout(self):
        before_files = self._files()
        gate = self.ask_wait = asyncio.Event()
        start = self.asked
        task = self.loop.create_task(send.push(self.sender, self.link, [self.src], delivery=DELIVERY))
        while self.asked == start and not task.done():
            await asyncio.sleep(0)
        if not task.done():
            task.cancel()
            try:
                await task
            except asyncio.CancelledError:
                pass
        await self._restart_sender()
        self.ask_wait = None
        gate.set()
        # Let the receiver finish the broken connection before the next step.
        async with asyncio.timeout(2):
            while self.receiver is not None and self.receiver.serving:
                await asyncio.sleep(0)
        if self._files() != before_files:
            self._fail("true-claims", "a timed-out attempt saved files")

    async def _change(self, same_meta: bool):
        self.version += 1
        self.content = pattern(self.version)
        if not same_meta:
            self.mtime_ns += 1_000_000_000
        self._write_source(self.content, self.mtime_ns)

    async def _stranger_send(self):
        before_files = self._files()
        was_saved = self.stranger_saved
        report = await send.push(self.stranger, self.link, [self.stranger_src], delivery=DELIVERY)
        files = self._files()
        # Nothing interferes with this one, so whatever the main sender did, it arrives.
        statuses = [item.get("status") for item in report.get("items", ())]
        if statuses != ["saved"] or self.stranger_content not in files.values():
            self._fail("no-inheritance", f"the other peer's own file did not arrive: {statuses}")
        self.stranger_saved = True
        if len(files) != len(before_files) + (0 if was_saved else 1):
            self._fail("no-inheritance", "the other peer inherited or overwrote a file")
        if not was_saved and report.get("resumed", {}).get(ITEM, 0):
            self._fail("no-inheritance", "the other peer resumed somebody else's partial")

    async def _stranger_check(self):
        status = await send.check(self.stranger, self.link, DELIVERY)
        files = self._files()
        if not self.stranger_saved:
            if status["state"] != "unknown":
                self._fail("no-inheritance", f"another peer saw {status['state']}")
        elif status["state"] == "ended":
            for item in status["items"].values():
                if item["status"] == "saved" and self.stranger_content not in files.values():
                    self._fail("complete-is-intact", "another peer's saved result has no file")

    async def _check(self):
        status = await send.check(self.sender, self.link, DELIVERY)
        files = self._files()
        if status["state"] == "ended":
            for item in status["items"].values():
                if item["status"] in ("saved", "received"):
                    if not any(pattern(v) in files.values() for v in range(self.version + 1)):
                        self._fail("complete-is-intact", "a saved result has no file with its digest")
                    if self.cancelled_delivery:
                        self._fail("stop-stays-stopped", "a cancelled delivery is reported saved")

    async def _refuse(self):
        before_files = self._files()
        before_partial = self._partial_bytes()
        self.allow = False
        try:
            report = await send.push(self.sender, self.link, [self.src], delivery=DELIVERY)
        finally:
            self.allow = True
        items = report.get("items", ())
        if report.get("declined") == "user_declined":
            if self._files() != before_files or self._partial_bytes() != before_partial:
                self._fail("stop-stays-stopped", "a refused offer left files or bytes")
            if any(i.get("status") in ("saved", "received") for i in items):
                self._fail("complete-is-intact", "a refused offer reported saved")
        else:
            self._after(report, self.content, before_files, before_partial)

    async def _cancel_item(self):
        before_files = self._files()
        before_partial = self._partial_bytes()
        task = self.loop.create_task(send.push(self.sender, self.link, [self.src], delivery=DELIVERY))
        while self._partial_bytes() < before_partial + 1 and not task.done():
            await asyncio.sleep(0)
        if not task.done():
            self.sender.cancel_items([ITEM])
        report = await task
        items = report.get("items", ())
        files = self._files()
        if any(i.get("status") == "cancelled" for i in items):
            self.cancelled_delivery = True
            if files != before_files:
                self._fail("stop-stays-stopped", "a cancelled item was saved")
            if self._partial_bytes() > before_partial:
                self._fail("stop-stays-stopped", "a cancelled item kept its partial file")
        else:
            self._after(report, self.content, before_files, before_partial)

    async def _act(self, name: str):
        if name == "send":
            await self._push(self.sender, self.src, DELIVERY, self.content)
        elif name == "retry_digests":
            await self._push(self.sender, self.src, DELIVERY, self.content, digests=True)
        elif name == "cut_at":
            await self._interrupt("cut", self.threshold)
        elif name == "stop_sender_at":
            await self._interrupt("stop_sender", self.threshold)
        elif name == "stop_receiver_at":
            await self._interrupt("stop_receiver", self.threshold)
        elif name == "restart_receiver":
            await self._drop_receiver(True)
            await self._open_receiver()
        elif name == "restart_sender":
            await self._restart_sender()
        elif name == "lose_receipt":
            if self.receiver is not None:
                self.receiver.store.remove("deliveries", [self.sender.id, DELIVERY])
            self.saved_delivery = False
            self.forgotten = True
        elif name == "timeout":
            await self._timeout()
        elif name == "change_file":
            await self._change(False)
        elif name == "change_same_meta":
            await self._change(True)
        elif name == "stranger_send":
            await self._stranger_send()
        elif name == "stranger_check":
            await self._stranger_check()
        elif name == "refuse":
            await self._refuse()
        elif name == "cancel_item":
            await self._cancel_item()
        elif name == "check":
            await self._check()
        elif name in ("send_beside", "send_to_both"):
            # A cancelled delivery is compared with all files, so nobody else sends meanwhile.
            await self._beside(both=name == "send_to_both" and not self.cancelled_delivery)

    def step(self, name: str, threshold: int):
        if self.receiver is None and name != "restart_receiver":
            self.step("restart_receiver", threshold)
        if self.cancelled_delivery and name in ("cancel_item", "lose_receipt"):
            name = "send"  # the receiver's record is all that keeps the cancel
        self.threshold = threshold
        self.trace.append(f"{name}({threshold})")
        self.loop.run_until_complete(self._act(name))

    @rule(name=st.sampled_from(CHOICES), threshold=st.integers(1, CUT_LIMIT))
    def act(self, name, threshold):
        self.step(name, threshold)


TRIALS = settings(
    max_examples=8,
    stateful_step_count=10,
    deadline=None,
    derandomize=True,
    database=None,
    phases=(Phase.generate, Phase.explain),
    suppress_health_check=[HealthCheck.too_slow, HealthCheck.data_too_large],
)


@pytest.fixture(autouse=True)
def note_all_sent(monkeypatch):
    """A cut can come after the last byte left the sender, and then `unconfirmed` is true."""
    send_body = send.Sending._send_body

    async def noting(self, *args):
        digest = await send_body(self, *args)
        ResumeMachine.all_sent = True
        return digest

    monkeypatch.setattr(send.Sending, "_send_body", noting)


def test_delivery_model(tmp_path):
    ResumeMachine.base_dir = tmp_path
    run_state_machine_as_test(ResumeMachine, settings=TRIALS)


@pytest.mark.parametrize(
    "steps",
    [
        "send change_file send",
        "send change_same_meta send",
        "send lose_receipt send stranger_send",
        "lose_receipt stop_sender_at send",
        "stop_receiver_at restart_receiver send",
        "cancel_item send",
        "stop_sender_at check send_beside send change_file send_beside check",
        "send_to_both send send_beside check",
        "stop_sender_at send_to_both lose_receipt send_to_both",
    ],
)
def test_delivery_steps(tmp_path, steps):
    """Orders that the short random run does not always reach."""
    ResumeMachine.base_dir = tmp_path
    machine = ResumeMachine()
    try:
        for name in steps.split():
            machine.step(name, CUT_LIMIT // 2)
    finally:
        machine.teardown()


@pytest.mark.skipif("DELIVERY_MODEL_SEED" not in os.environ, reason="nightly long random search")
def test_delivery_model_long(tmp_path):
    class Long(ResumeMachine):
        pass

    ResumeMachine.base_dir = tmp_path
    end = time.monotonic() + int(os.environ.get("DELIVERY_MODEL_SECONDS", "0"))
    for n in itertools.count(int(os.environ["DELIVERY_MODEL_SEED"])):
        print(f"DELIVERY_MODEL_SEED={n}", flush=True)
        run_state_machine_as_test(seed(n)(Long), settings=settings(TRIALS, stateful_step_count=40, derandomize=False))
        if time.monotonic() >= end:
            break
