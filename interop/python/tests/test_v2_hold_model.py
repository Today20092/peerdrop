"""Model tests for §11.11. The rules are in docs/agents/hold-model-rules.md."""

import asyncio
import base64
import itertools
import os
import tempfile
import time
from contextlib import contextmanager
from io import BytesIO
from pathlib import Path

import pytest
from blake3 import blake3
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey
from hypothesis import HealthCheck, Phase, seed, settings
from hypothesis import strategies as st
from hypothesis.stateful import RuleBasedStateMachine, rule, run_state_machine_as_test

from test_v2_holding import OTHER
from test_v2_hold_room import YES, peer_id
from test_v2_hold_upload import Stream
from test_v2_seal import DAY, H, R, S, SENDER, SEED, VERSION, setup

from peerdrop_py.rules import Declined
from peerdrop_py.v2 import hold, holding, room, seal, upload
from peerdrop_py.v2.data import Header
from peerdrop_py.v2.room import Placements, Totals
from peerdrop_py.v2.trust import Trust

NOW = 1_800_000_000_000
A, B, C = S, OTHER, peer_id(10)
SEED_OF = {A: SENDER, B: bytes([3]) * 32, C: bytes([10]) * 32}
FREE = 1 << 40
PLACEMENTS = 2
TOTALS = Totals(4 << 20, PLACEMENTS, 1 << 20)
SOURCE = bytes((i * 37) % 251 for i in range(300))
SEALED_BYTES = seal.sealed_bytes(len(SOURCE))
RAW = bytes((i * 11 + 3) % 256 for i in range(SEALED_BYTES))
OFFER_ITEM = {"id": "0", "kind": "file", "path": "0", "size": SEALED_BYTES}
SEAL_KEY = X25519PrivateKey.generate().public_key().public_bytes_raw().hex()


def permission(sender: str, name: str) -> dict:
    signed = NOW - 60_000
    p = hold.Permission(f"p-{name}", R, sender, H, 1 << 20, signed, signed + 90 * DAY, SEAL_KEY)
    return hold.sign_permission(SEED, p)


PERM = {A: permission(A, "a"), B: permission(B, "b"), C: permission(C, "c")}


class ClockProxy:
    def __init__(self):
        self.reset()

    def reset(self):
        self.wall_ms, self.mono_s, self.blocked = NOW, 0.0, set()

    def wall(self) -> int:
        return self.wall_ms

    def monotonic(self) -> float:
        return self.mono_s

    def advance(self, ms: int):
        self.wall_ms += ms
        self.mono_s += ms / 1000


class SlowStream(Stream):
    def __init__(self, data: bytes, clock: ClockProxy):
        super().__init__(data)
        self.clock = clock

    async def read(self, n: int) -> bytes:
        if self.read_from.tell() >= len(self.read_from.getvalue()):
            return b""
        self.clock.advance(100_000)
        return await super().read(min(n, 32))


class Placed:
    def __init__(self, sender, hold_id, request, expires):
        self.sender, self.hold_id, self.request, self.expires = sender, hold_id, request, expires
        self.uploaded = self.lost = self.seen_held = False


async def yes(_):
    return YES


class Attempt:
    """An upload that goes on while other things happen, here and in the other process. It is its own stream."""

    def __init__(self, machine, p, again):
        self.holder, self.p, self.clock = machine.holder, p, machine.clock
        self.staged = machine.stage(p)
        writer = self.writer = self.staged.__enter__()
        self.at = 0 if again else writer.offset
        self.left, self.over = b"", False
        self.more, self.hungry = asyncio.Event(), asyncio.Event()
        self.loop = asyncio.new_event_loop()
        self.loop.time = self.clock.monotonic  # so that it saves when the model says so
        header = Header("t", "0", self.at, SEALED_BYTES - self.at)
        self.task = self.loop.create_task(writer.receive(header, self, OFFER_ITEM, blake3(RAW[: self.at])))

    async def read(self, n):
        while not self.left and not self.over:
            self.more.clear()
            self.hungry.set()
            await self.more.wait()
        data, self.left = self.left[:n], self.left[n:]
        return data

    def go_on(self, n=None):
        """Takes `n` bytes or all. True while it waits for more."""
        end = SEALED_BYTES if n is None else min(SEALED_BYTES, self.at + n)
        self.left += RAW[self.at : end] + (blake3(RAW).digest() if n is None else b"")
        self.at = end
        self.over = n is None
        self.hungry.clear()
        self.more.set()

        async def until():
            hungry = asyncio.create_task(self.hungry.wait())
            await asyncio.wait({self.task, hungry}, return_when=asyncio.FIRST_COMPLETED)
            hungry.cancel()

        self.loop.run_until_complete(until())
        return not self.task.done()

    def end(self, dies=False):
        """What failed, if it was over already."""
        over = self.task.done()
        self.writer.refused |= dies  # so that it saves nothing more
        self.task.cancel()
        (error,) = self.loop.run_until_complete(asyncio.gather(self.task, return_exceptions=True))
        self.staged.__exit__(None, None, None)
        self.loop.run_until_complete(self.loop.shutdown_default_executor())
        self.loop.close()
        return error if over else None


class HolderMachine(RuleBasedStateMachine):
    base_dir: Path
    shared_proxy: ClockProxy
    WEIGHTS = {
        "reserve_a": 8,
        "reserve_b": 8,
        "reserve_c": 1,
        "upload_partial": 2,
        "slow_upload": 2,
        "upload_complete": 16,
        "commit": 20,
        "stop": 12,
        "drop": 8,
        "crash": 2,
        "restart": 1,
        "time_day": 1,
        "clock_back": 1,
        "lose_file": 1,
        "block_delete": 1,
        "unblock": 1,
        "holding": 1,
        "pair": 8,
        "unpair": 20,
        "stranger_probe": 4,
        "other_process": 12,
        "begin": 12,
        "go_on": 6,
        "finish": 6,
        "die": 3,
    }

    def __init__(self):
        super().__init__()
        self.root = Path(tempfile.mkdtemp(dir=self.base_dir))
        self.proxy = self.clock = self.shared_proxy
        self.clock.reset()
        self.home = self.root / "holder"
        self.trust = Trust(self.home)
        self.trust.pin(A, [], "a")
        self.trust.pin(B, [], "b")
        self.holder = self.trust.room
        self.holder.open(TOTALS)
        self.next_id = 0
        self.placements: list[Placed] = []
        self.held: dict[tuple[str, str], Placed] = {}
        self.max_charge: dict[tuple[str, str], int] = {}
        self.on = True
        self.other: Trust | None = None  # a second process on the same store, once it was started
        self.attempt: Attempt | None = None
        self.trace: list[str] = []

    def teardown(self):
        if self.attempt:
            self.attempt.end()

    def runs(self, p) -> bool:
        return self.attempt is not None and self.attempt.p is p

    @contextmanager
    def stage(self, p):
        runs = self.runs(p)
        stored, now = self.stored(p.sender, p.hold_id), self.clock.wall()
        unsure = room._uncertain(stored, hold.read_permission(p.request["permission"], R), now)
        try:
            with upload.stage(self.holder, H, p.sender, p.request, self.offer(p), lambda: FREE, self.clock.wall) as w:
                if runs:
                    raise AssertionError(f"one-writer: a second attempt writes {p.hold_id}; steps={self.trace}")
                yield w
        except Declined as e:
            if runs and e.reason != "busy":
                raise AssertionError(f"one-writer: expected busy for {p.hold_id}, got {e.reason}") from e
            if e.reason == "busy" and not runs and not unsure:
                raise AssertionError(f"one-writer: {p.hold_id} is busy, but nobody writes it") from e
            raise

    def check_attempt(self):
        """The file of the attempt has its bytes and no others, whatever somebody else did."""
        if self.attempt and self.there(self.attempt.p):
            path = self.path_of(self.attempt.p.sender, self.attempt.p.hold_id)
            if path and path.read_bytes() != RAW[: self.attempt.at]:
                raise AssertionError(f"one-writer: somebody else changed {self.attempt.p.hold_id}; steps={self.trace}")

    def go_on(self, n=None):
        """The attempt gets its next bytes. It may fail only if its placement ended."""
        a = self.attempt
        assert a is not None
        if a.go_on(n):
            return
        self.attempt = None
        error = a.end()
        if error is None:
            a.p.uploaded = True
        elif self.there(a.p):
            raise AssertionError(f"one-writer: the attempt at {a.p.hold_id} broke: {error!r}; steps={self.trace}")

    def end_attempt(self, holder):
        if self.attempt and self.attempt.holder is holder:
            self.attempt.end(dies=True)
            self.attempt = None

    def record(self) -> dict:
        return self.holder._read("room") or {"totals": None, "placed": [], "ended": []}

    def stored(self, sender: str, hold_id: str) -> dict | None:
        return next((p for p in self.record()["placed"] if (p["sender"], p["hold_id"]) == (sender, hold_id)), None)

    def path_of(self, sender: str, hold_id: str) -> Path | None:
        p = self.stored(sender, hold_id)
        return self.home / "holding" / f"{p['file']}.sealed" if p and "file" in p else None

    def answer(self, request: dict, sender: str, decide=yes):
        try:
            return asyncio.run(
                self.holder.answer(request, H, sender, "192.0.2.1", decide, lambda: FREE, lambda: self.clock.wall())
            )
        except Exception as e:
            raise AssertionError(f"stuck-isolated: {request['op']} raised {type(e).__name__}: {e}") from e

    def status(self, hold_id: str):
        req = {"type": holding.TYPE, "op": "status", "hold_id": hold_id, "sender": A}
        reply, _ = self.answer(req, A)
        return None if not reply else tuple(sorted(reply.items()))

    def a_statuses(self):
        now = self.clock.wall()
        rec = self.record()
        seen: dict[str, int] = {}
        for p in rec["placed"]:
            if p["sender"] == A and p.get("expires_at_ms", 0) > now:
                seen[p["hold_id"]] = p["expires_at_ms"]
        for e in rec.get("ended", []):
            if e["sender"] == A and e["expires_at_ms"] > now:
                seen[e["hold_id"]] = e["expires_at_ms"]
        return {hold_id: (expires, self.status(hold_id)) for hold_id, expires in seen.items()}

    def check_a_same(self, before):
        after = self.a_statuses()
        for hold_id, (expires, was) in before.items():
            if self.clock.wall() >= expires:
                continue
            now = after.get(hold_id)
            if now is None:
                now = (expires, self.status(hold_id))
            if now[1] != was:
                raise AssertionError(
                    f"other-isolated: action {self.trace[-1]} changed {hold_id} from {was} "
                    f"to {now[1]}; steps={self.trace}"
                )

    def first(self, pred):
        return next((p for p in self.placements if pred(p)), None)

    def there(self, p):
        stored = self.stored(p.sender, p.hold_id)
        return (
            not p.lost
            and stored is not None
            and "deleting" not in stored
            and "evidence" not in stored
            and p.expires > self.clock.wall()
        )

    def uploadable(self, p):
        # A competing attempt must get busy even on the last charged window.
        stored = self.stored(p.sender, p.hold_id) or {}
        return self.there(p) and (self.runs(p) or stored.get("received", 0) <= 2 * SEALED_BYTES)

    def can_lose(self, p):
        """Not under an attempt: whether an open file can go depends on the system."""
        path = self.path_of(p.sender, p.hold_id)
        deleting = "deleting" in (self.stored(p.sender, p.hold_id) or {})  # the next look may remove it
        return not self.runs(p) and not deleting and path is not None and path.is_file()

    def commit_target(self):
        now = self.clock.wall()
        ready = [
            p
            for p in self.placements
            if not p.lost
            and p.uploaded
            and (stored := self.stored(p.sender, p.hold_id)) is not None
            and "deleting" not in stored
            and "evidence" not in stored
            and p.expires > now
        ]
        if ready:
            return ready[0]
        for p in self.placements:
            stored = self.stored(p.sender, p.hold_id)
            if (
                not p.lost
                and stored is not None
                and "deleting" not in stored
                and "evidence" not in stored
                and "file" in stored
                and p.expires > now
            ):
                return p
        return None

    def offer(self, p: Placed) -> dict:
        return {
            "delivery_id": p.request["upload_id"],
            "x-peerdrop-hold": p.hold_id,
            "items": [OFFER_ITEM],
        }

    def do_upload(self, p: Placed, slow=False, partial=False):
        async def go():
            with self.stage(p) as writer:
                if slow:
                    data = RAW + blake3(RAW).digest()
                    await writer.receive(
                        Header("t", "0", 0, SEALED_BYTES), SlowStream(data, self.clock), OFFER_ITEM, None
                    )
                    return
                stored = self.stored(p.sender, p.hold_id) or {}
                offset = stored.get("offset", 0)
                if partial:
                    some = RAW[: len(self.trace) * 7 % (SEALED_BYTES // 2) + 1]
                    try:
                        await writer.receive(Header("t", "0", 0, SEALED_BYTES), Stream(some), OFFER_ITEM, None)
                    except Exception as e:
                        if type(e).__name__ not in ("ItemFailed", "Declined"):
                            raise
                    return
                prefix = blake3(RAW[:offset]) if offset else None
                body = RAW[offset:] + blake3(RAW).digest()
                await writer.receive(Header("t", "0", offset, SEALED_BYTES - offset), Stream(body), OFFER_ITEM, prefix)

        asyncio.run(go())

    def evidence(self, p: Placed) -> dict:
        ctx = seal.Context(H, p.hold_id, p.request["upload_id"], SEALED_BYTES, p.expires, p.request["permission"])
        c = ctx.digest(hold.read_permission(p.request["permission"], R))
        env = b"e" * 560
        digest = blake3(RAW).hexdigest()
        fields = {
            "upload_id": p.request["upload_id"],
            "sealed_bytes": SEALED_BYTES,
            "expires_at_ms": p.expires,
            "context_blake3": c.hex(),
            "sealed_blake3": digest,
            "envelope_blake3": blake3(env).hexdigest(),
        }
        return {
            "envelope": base64.b64encode(env).decode(),
            "proof": hold._sign(SEED_OF[p.sender], seal.PROOF, fields),
            "digest": digest,
        }

    def check_held(self, p: Placed, reply: dict):
        digest = blake3(RAW).hexdigest()
        stored = self.stored(p.sender, p.hold_id)
        path = self.path_of(p.sender, p.hold_id)
        ok = (
            reply.get("state") in ("held", "standby")
            and reply.get("sealed_blake3") == digest
            and stored is not None
            and "evidence" in stored
            and stored.get("digest") == digest
            and path is not None
            and path.is_file()
            and path.read_bytes() == RAW
        )
        if not ok:
            raise AssertionError(f"held-complete: {p.hold_id} is not the complete stored file")

    def after(self, target: str | None, allowed: str | None = None):
        now = self.clock.wall()
        rec = self.record()
        placed = {(p["sender"], p["hold_id"]): p for p in rec["placed"]}
        for key, p in list(self.held.items()):
            if key not in placed:
                own = allowed in ("stop", "drop", "unpair", "lose_file") and target == p.sender
                if not (p.lost or now >= p.expires or allowed in ("holding", "unblock") or own):
                    raise AssertionError(f"held-removed: {self.trace[-1]} removed held {p.hold_id}")
                self.held.pop(key, None)
        for p in self.placements:
            stored = placed.get((p.sender, p.hold_id))
            if stored and not self.runs(p):  # an attempt gets back what it does not use
                key = (p.sender, p.hold_id)
                charge = stored.get("received", 0)
                if charge < self.max_charge.get(key, 0):
                    raise AssertionError(f"budget-kept: charged bytes fell for {p.hold_id}")
                self.max_charge[key] = max(self.max_charge.get(key, 0), charge)
        self.placements = [p for p in self.placements if (p.sender, p.hold_id) in placed]
        if rec["totals"]:
            limit = rec["totals"]["placements"]
            known: dict[str, int] = {}
            strangers = 0
            for e in rec.get("ended", []):
                if self.trust.paired(e["sender"]):
                    known[e["sender"]] = known.get(e["sender"], 0) + 1
                else:
                    strangers += 1
            if strangers > limit or any(n > limit for n in known.values()):
                raise AssertionError(f"lists-bounded: ended list {known}, strangers {strangers} > {limit}")

    def action(self, name: str):
        self.trace.append(name)
        if name.startswith("reserve_"):
            sender = {"reserve_a": A, "reserve_b": B, "reserve_c": C}[name]
            before = self.a_statuses() if sender != A else None
            self.next_id += 1
            hid = f"h{self.next_id}"
            req = {
                "type": holding.TYPE,
                "op": "reserve",
                "hold_id": hid,
                "sender": sender,
                "recipient": R,
                "upload_id": f"u{self.next_id}",
                "sealed_bytes": SEALED_BYTES,
                "expires_at_ms": self.clock.wall() + DAY,
                "permission": PERM[sender],
            }
            reply, _ = self.answer(req, sender)
            if reply and reply.get("state") == "reserved":
                self.placements.append(Placed(sender, hid, req, reply["expires_at_ms"]))
            self.after(sender)
            if before is not None:
                self.check_a_same(before)
            return
        if name == "pair":
            if self.trust.paired(B):
                return
            before = self.a_statuses()
            self.trust.pin(B, [], "b")
            self.after(B)
            self.check_a_same(before)
            return
        if name == "unpair":
            if not self.trust.paired(B):
                return
            if not any(p.sender == B and self.stored(p.sender, p.hold_id) is not None for p in self.placements):
                return
            before = self.a_statuses()
            self.trust.unpair(B)
            self.after(B, "unpair")
            self.check_a_same(before)
            return
        if name == "unblock":
            self.proxy.blocked.clear()
            try:
                self.holder.taken(self.clock.wall())
            except Exception as e:
                raise AssertionError(f"stuck-isolated: cleanup raised {e}") from e
            self.after(None, "unblock")
            return
        if name == "holding":
            self.on = not self.on
            try:
                self.holder.open(TOTALS if self.on else None)
            except Exception as e:
                raise AssertionError(f"stuck-isolated: holding raised {e}") from e
            self.after(None, "holding")
            return
        if name == "other_process":
            other = self.other
            if other is None:
                other = Trust(self.home)
                other.room.open(TOTALS if self.on else None)
            self.other, self.trust = self.trust, other
            self.holder = other.room
            self.after(None)
            return
        if name == "begin":
            p = self.first(lambda q: self.uploadable(q) and not q.uploaded)
            assert p is not None
            try:
                self.attempt = Attempt(self, p, again=len(self.trace) % 3 == 0)
            except Declined:
                return
            self.go_on(len(self.trace) * 7 % 50 + 1)
            self.after(None)
            return
        if name == "go_on":
            if len(self.trace) % 2:
                self.clock.advance(1_001)  # it saves what it has
            self.go_on(len(self.trace) * 7 % 50 + 1)
            self.after(None)
            return
        if name == "finish":
            self.go_on()
            self.after(None)
            return
        if name == "die":  # the process that uploads, with all that it did not save
            assert self.attempt is not None
            dead = self.attempt.holder
            self.end_attempt(dead)
            if dead is self.holder:
                self.trust = Trust(self.home)
                self.holder = self.trust.room
            else:
                self.other = None
            self.after(None)
            return
        if name == "restart":
            self.end_attempt(self.holder)
            self.trust = Trust(self.home)
            self.holder = self.trust.room
            self.after(None)
            return
        if name in ("time_day", "clock_back"):
            if name == "clock_back":
                self.clock.wall_ms = NOW - 120_000
            else:
                self.clock.advance(DAY)
            try:
                self.holder.taken(self.clock.wall())
            except Exception as e:
                raise AssertionError(f"stuck-isolated: time raised {e}") from e
            self.after(None)
            return
        if name == "upload_partial":
            p = self.first(lambda q: self.uploadable(q) and not q.uploaded)
            assert p is not None
            try:
                self.do_upload(p, partial=True)
            except Declined:
                return
            self.after(p.sender)
            return
        if name == "slow_upload":
            p = self.first(
                lambda q: self.uploadable(q) and (self.stored(q.sender, q.hold_id) or {}).get("offset", 0) == 0
            )
            assert p is not None
            try:
                self.do_upload(p, slow=True)
            except Declined:
                return
            except AssertionError:
                raise
            except Exception as e:
                raise AssertionError(f"slow-upload-kept: {e}") from e
            stored = self.stored(p.sender, p.hold_id)
            if not stored or stored.get("digest") != blake3(RAW).hexdigest():
                raise AssertionError("slow-upload-kept: steady upload vanished")
            p.uploaded = True
            self.after(p.sender)
            return
        if name == "upload_complete":
            p = self.first(lambda q: self.uploadable(q) and not q.uploaded)
            assert p is not None
            try:
                self.do_upload(p)
            except Declined:
                return
            p.uploaded = True
            self.after(p.sender)
            return
        if name == "crash":
            p = self.first(
                lambda q: self.uploadable(q) and (self.stored(q.sender, q.hold_id) or {}).get("file") is None
            )
            assert p is not None
            real = upload.Upload.checkpoint

            async def boom(self, more=False, digest=None):
                raise RuntimeError("crash before a sync")

            async def go():
                upload.Upload.checkpoint = boom
                try:
                    with self.stage(p) as writer:
                        await writer.receive(Header("t", "0", 0, SEALED_BYTES), Stream(RAW[:32]), OFFER_ITEM, None)
                except RuntimeError:
                    pass
                finally:
                    upload.Upload.checkpoint = real

            try:
                asyncio.run(go())
            except Declined:
                return
            self.after(p.sender)
            return
        if name == "commit":
            p = self.commit_target()
            assert p is not None
            before = self.a_statuses() if p.sender != A else None
            ev = self.evidence(p)
            req = {
                "type": holding.TYPE,
                "op": "commit",
                "hold_id": p.hold_id,
                "sender": p.sender,
                "upload_id": p.request["upload_id"],
                "sealed_blake3": ev["digest"],
                "standby": self.placements.index(p) % 2 == 1,
                "envelope": ev["envelope"],
                "proof": ev["proof"],
            }
            reply, _ = self.answer(req, p.sender)
            if reply and reply.get("state") in ("held", "standby"):
                if self.runs(p):
                    raise AssertionError(f"one-writer: {p.hold_id} is held while an attempt writes it")
                self.check_held(p, reply)
                self.held[(p.sender, p.hold_id)] = p
                p.seen_held = True
            self.after(p.sender)
            if before is not None:
                self.check_a_same(before)
            return
        if name == "stop":
            p = self.held_first()
            assert p is not None
            before = self.a_statuses() if p.sender != A else None
            req = {"type": holding.TYPE, "op": "stop", "hold_id": p.hold_id, "sender": p.sender}
            self.answer(req, p.sender)
            self.after(p.sender, "stop")
            if before is not None:
                self.check_a_same(before)
            return
        if name == "drop":
            p = self.held_first()
            assert p is not None
            before = self.a_statuses() if p.sender != A else None
            try:
                self.holder.free(p.sender, p.hold_id)
            except Exception as e:
                raise AssertionError(f"stuck-isolated: drop raised {e}") from e
            self.after(p.sender, "drop")
            if before is not None:
                self.check_a_same(before)
            return
        if name == "lose_file":
            p = self.first(self.can_lose)
            assert p is not None
            before = self.a_statuses() if p.sender != A else None
            path = self.path_of(p.sender, p.hold_id)
            assert path is not None
            try:
                path.unlink()
                p.lost = True
            except OSError:
                return
            self.after(p.sender, "lose_file")
            if before is not None:
                self.check_a_same(before)
            return
        if name == "block_delete":
            p = self.first(self.can_lose)
            assert p is not None
            before = self.a_statuses() if p.sender != A else None
            self.proxy.blocked.add(str(self.path_of(p.sender, p.hold_id)))
            self.after(p.sender)
            if before is not None:
                self.check_a_same(before)
            return
        if name == "stranger_probe":
            rec = self.record()
            others = [x for x in rec["placed"] + rec.get("ended", []) if x["sender"] != C]
            if not others:
                return
            owner, existing, missing = others[0]["sender"], others[0]["hold_id"], f"absent{self.next_id}"

            def norm(reply):
                return None if not reply else tuple(sorted((k, v) for k, v in reply.items() if k != "hold_id"))

            # The stranger names itself, then the owner.
            for op, named in (("status", C), ("status", owner), ("stop", C), ("stop", owner)):
                req = {"type": holding.TYPE, "op": op, "hold_id": existing, "sender": named}
                same, _ = self.answer(req, C)
                missing_req = req | {"hold_id": missing}
                none, _ = self.answer(missing_req, C)
                if norm(same) != norm(none):
                    raise AssertionError(
                        f"stranger-isolated: {op} on {existing} differed from missing; steps={self.trace}"
                    )
            self.after(C)
            return

    def choices(self) -> list[str]:
        names = ["restart", "time_day", "clock_back", "holding", "other_process"]
        if self.attempt:
            names += ["go_on", "finish", "die"]
        rec = self.record()
        if any(x["sender"] != C for x in rec["placed"] + rec.get("ended", [])):
            names.append("stranger_probe")
        if self.on and len(self.record()["placed"]) < PLACEMENTS:
            for sender, name in ((A, "reserve_a"), (B, "reserve_b"), (C, "reserve_c")):
                if sender != B or self.trust.paired(B):
                    names.append(name)
        if self.commit_target():
            names += ["commit"]
        if self.first(lambda q: self.uploadable(q) and not q.uploaded):
            names += ["upload_partial", "upload_complete"]
            if not self.attempt:
                names.append("begin")
        if self.first(
            lambda q: (
                self.uploadable(q) and not q.uploaded and (self.stored(q.sender, q.hold_id) or {}).get("offset", 0) == 0
            )
        ):
            names.append("slow_upload")
        if self.first(lambda q: self.uploadable(q) and (self.stored(q.sender, q.hold_id) or {}).get("file") is None):
            names += ["crash"]
        if self.first(lambda q: self.stored(q.sender, q.hold_id) is not None):
            names += ["stop", "drop"]
        if self.first(self.can_lose):
            names += ["lose_file", "block_delete"]
        if self.proxy.blocked:
            names += ["unblock"]
        weighted = [name for name in names for _ in range(self.WEIGHTS[name]) if name != "unpair"]
        if self.attempt and "upload_partial" in names:  # so that the two processes meet
            there = self.attempt.holder is not self.holder
            weighted += (["upload_partial", "upload_complete"] if there else ["other_process"]) * 20
        if not self.trust.paired(B):
            weighted += ["pair"] * self.WEIGHTS["pair"]
        else:
            b_stored = [
                stored
                for p in self.placements
                if p.sender == B and (stored := self.stored(p.sender, p.hold_id)) is not None
            ]
            if any("evidence" in p for p in b_stored):
                weighted += ["unpair"] * self.WEIGHTS["unpair"]
            elif b_stored:
                weighted.append("unpair")
        return weighted

    def held_first(self):
        return self.first(lambda q: self.stored(q.sender, q.hold_id) is not None and q.seen_held) or self.first(
            lambda q: self.stored(q.sender, q.hold_id) is not None
        )

    @rule(data=st.data())
    def act(self, data):
        self.action(data.draw(st.sampled_from(self.choices())))
        self.check_attempt()


TRIALS = settings(
    max_examples=20,
    stateful_step_count=40,
    deadline=None,
    derandomize=True,
    database=None,
    phases=(Phase.generate, Phase.explain),
    suppress_health_check=[HealthCheck.too_slow, HealthCheck.data_too_large],
)


def patch_time(monkeypatch, proxy):
    monkeypatch.setattr(room, "time", proxy)
    monkeypatch.setattr(upload, "time", proxy)
    monkeypatch.setattr(room, "now_ms", proxy.wall)
    monkeypatch.setattr(holding, "now_ms", proxy.wall)
    monkeypatch.setattr(upload, "now_ms", proxy.wall)
    original_unlink = Path.unlink

    def unlink(self, *args, **kwargs):
        if str(self) in proxy.blocked:
            raise PermissionError("blocked for the model")
        return original_unlink(self, *args, **kwargs)

    monkeypatch.setattr(Path, "unlink", unlink)


def test_hold_model(tmp_path, monkeypatch):
    proxy = ClockProxy()
    patch_time(monkeypatch, proxy)
    HolderMachine.base_dir = tmp_path
    HolderMachine.shared_proxy = proxy
    run_state_machine_as_test(HolderMachine, settings=TRIALS)


@pytest.mark.skipif("HOLD_MODEL_SEED" not in os.environ, reason="nightly long random search")
def test_hold_model_long(tmp_path, monkeypatch):
    """Rounds with the seeds from HOLD_MODEL_SEED up, for HOLD_MODEL_SECONDS (one round without it).
    It ends by itself, so that a timeout is a failure."""

    class Long(HolderMachine):  # so that the seed stays off the short test
        pass

    proxy = ClockProxy()
    patch_time(monkeypatch, proxy)
    HolderMachine.base_dir = tmp_path
    HolderMachine.shared_proxy = proxy
    end = time.monotonic() + int(os.environ.get("HOLD_MODEL_SECONDS", "0"))
    for n in itertools.count(int(os.environ["HOLD_MODEL_SEED"])):
        print(f"HOLD_MODEL_SEED={n}", flush=True)
        run_state_machine_as_test(seed(n)(Long), settings=settings(TRIALS, stateful_step_count=180, derandomize=False))
        if time.monotonic() >= end:
            break


def test_the_last_window_still_has_one_writer(tmp_path, monkeypatch):
    proxy = ClockProxy()
    patch_time(monkeypatch, proxy)
    HolderMachine.base_dir = tmp_path
    HolderMachine.shared_proxy = proxy
    m = HolderMachine()
    try:
        for step in "reserve_a begin die begin die begin other_process upload_complete finish commit".split():
            assert step in m.choices()
            m.action(step)
            m.check_attempt()
        assert len(m.held) == 1
    finally:
        m.teardown()


def test_a_restart_keeps_the_idle_time(tmp_path, monkeypatch):
    proxy = ClockProxy()
    patch_time(monkeypatch, proxy)
    HolderMachine.base_dir = tmp_path
    HolderMachine.shared_proxy = proxy
    m = HolderMachine()
    m.action("reserve_a")
    m.action("upload_partial")
    for _ in range(10):
        proxy.advance(60_000)
        m.holder.taken(proxy.wall())
    assert m.holder.taken(proxy.wall())[0] == 1
    m.action("restart")
    del m.trace[1:]  # its length says how many bytes come
    m.action("upload_partial")  # the same bytes again are no progress
    for _ in range(10):
        proxy.advance(60_000)
        m.holder.taken(proxy.wall())
    assert m.holder.taken(proxy.wall())[0] == 0, "budget-kept: a restart gave back idle time"


def test_stranger_does_not_learn_another_senders_hold_id(tmp_path, monkeypatch):
    proxy = ClockProxy()
    patch_time(monkeypatch, proxy)
    HolderMachine.base_dir = tmp_path
    HolderMachine.shared_proxy = proxy
    m = HolderMachine()
    m.action("reserve_a")
    m.action("stranger_probe")


def test_hold_sender_model(tmp_path, monkeypatch):
    proxy = ClockProxy()
    patch_time(monkeypatch, proxy)
    proxy.reset()
    source = tmp_path / "source"
    with source.open("w+b") as f:
        f.write(SOURCE)
        f.flush()
        s, _, id, _, _ = setup(tmp_path / "sender", f)
        s.seal_file(id, SENDER, VERSION, f, BytesIO())
    s.uploaded(id)
    assert s.commit(id, proxy.wall()) is not None
    for reopened in (s, Placements(tmp_path / "sender")):
        for now in (proxy.wall(), proxy.wall() + 60_000, proxy.wall() - 60_000):
            due = reopened.due(id, now)
            assert not due or due["op"] != "reserve", "no-reserve-after-commit: reserve after commit"
    s.stop(id, proxy.wall())
    due = Placements(tmp_path / "sender").due(id, proxy.wall())
    assert not due or due["op"] != "reserve", "no-reserve-after-commit: reserve after stop"
