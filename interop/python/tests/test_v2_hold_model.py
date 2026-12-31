"""Model tests for the holder and sender records of §11.11. The written rules are in
docs/agents/hold-model-rules.md; the Rust model test checks the same rules."""

import asyncio
import base64
import shutil
import tempfile
from io import BytesIO
from pathlib import Path

from blake3 import blake3
from hypothesis import HealthCheck, settings
from hypothesis.stateful import RuleBasedStateMachine, precondition, rule, run_state_machine_as_test
from hypothesis import strategies as st

from peerdrop_py.v2 import hold, holding, room, seal, upload
from peerdrop_py.v2.data import Header
from peerdrop_py.v2.room import Answer, Placements, Room, Totals
from peerdrop_py.v2.trust import Trust

DAY = 86_400_000
NOW = 1_800_000_000_000
SEED = bytes([1]) * 32
S_SEED = bytes([2]) * 32
X_SEED = bytes([10]) * 32
R, S, H, X = (hold._public(seed) for seed in (SEED, S_SEED, bytes([4]) * 32, X_SEED))
ADDRESS = "192.0.2.1"
FREE = 1 << 40
PLACEMENTS = 2
TOTALS = Totals(4 << 20, PLACEMENTS, 1 << 20)
SOURCE = bytes((i * 37) % 251 for i in range(300))
SEALED_BYTES = seal.sealed_bytes(len(SOURCE))
RAW = bytes((i * 11 + 3) % 256 for i in range(SEALED_BYTES))
VERSION = seal.Snapshot("v1", seal.Item("delivery", "item", "generated.bin", None))
OFFER_ITEM = {"id": "0", "kind": "file", "path": "0", "size": SEALED_BYTES}


class FakeClock:
    def __init__(self, wall_ms: int, mono_s: float = 0.0):
        self.wall_ms, self.mono_s = wall_ms, mono_s

    def wall(self) -> int:
        return self.wall_ms

    def monotonic(self) -> float:
        return self.mono_s

    def advance(self, ms: int):
        self.wall_ms += ms
        self.mono_s += ms / 1000

    def set_wall(self, wall_ms: int):
        self.wall_ms = wall_ms


class ClockProxy:
    """The patched modules see the clock and blocked deletions of the current Hypothesis example."""

    def __init__(self):
        self.clock = FakeClock(NOW)
        self.blocked: set[str] = set()

    def wall(self) -> int:
        return self.clock.wall()

    def monotonic(self) -> float:
        return self.clock.monotonic()


class Stream:
    def __init__(self, data: bytes):
        self.remaining = BytesIO(data)

    async def read(self, n: int) -> bytes:
        return self.remaining.read(n)


class SlowStream(Stream):
    """A slow but steady upload. Fake time moves while every read returns new bytes at once."""

    def __init__(self, data: bytes, clock: FakeClock, step_ms: int, chunk: int):
        super().__init__(data)
        self.clock, self.step_ms, self.chunk = clock, step_ms, chunk

    async def read(self, n: int) -> bytes:
        if self.remaining.tell() >= len(self.remaining.getvalue()):
            return b""
        self.clock.advance(self.step_ms)
        return self.remaining.read(min(n, self.chunk))


class Placed:
    """Only what the holder already answered or stored about one placement."""

    def __init__(self, sender: str, hold_id: str, request: dict, expires_at_ms: int):
        self.sender, self.hold_id, self.request = sender, hold_id, request
        self.upload_id = request["upload_id"]
        self.sealed_bytes = request["sealed_bytes"]
        self.expires_at_ms = expires_at_ms
        self.raw = RAW
        self.uploaded = False
        self.seen_held = False
        self.present = True
        self.state = "reserved"


class HoldHolderMachine(RuleBasedStateMachine):
    base_dir: Path
    shared_proxy: ClockProxy

    def __init__(self):
        super().__init__()
        self.root = Path(tempfile.mkdtemp(dir=self.base_dir))
        proxy = self.shared_proxy
        self.proxy = proxy
        self.clock = FakeClock(NOW)
        proxy.clock = self.clock
        proxy.blocked = set()
        self.holder_home = self.root / "holder"
        self.sender_home = self.root / "sender"
        self.trust = Trust(self.holder_home)
        self.trust.pin(S, [], "known")
        self.holder = Room(self.holder_home)
        self.holder.trust = self.trust
        self.holder.open(TOTALS)
        self.source_path = self.root / "source.bin"
        self.source_path.write_bytes(SOURCE)
        self.sender = Placements(self.sender_home)
        self.permission = {}
        self.sender_seed = {S: S_SEED, X: X_SEED}
        for sender, seed in ((S, S_SEED), (X, X_SEED)):
            h = holding.Holding(self.sender_home)
            h.choose(R, sender, holding.Choice((H,), False, 1 << 20))
            ask = next(r for r in h.due(SEED, R, sender, False, now=self.clock.wall()) if r["op"] == "allow")
            answer = h.answer(ask, sender, R, True, now=self.clock.wall())
            assert answer and answer["state"] == "stored"
            self.permission[sender] = ask["permission"]
        self.next_id = 0
        self.next_sender_id = 0
        self.placements: list[Placed] = []
        self.held_history: list[Placed] = []
        self.max_charge: dict[tuple[str, str], int] = {}
        self.last_action = "init"
        self.holding_on = True
        self.sender_placements: list[str] = []
        self.possible_commit: set[str] = set()
        self.sender = Placements(self.sender_home)

    def teardown(self):
        shutil.rmtree(self.root, ignore_errors=True)
        super().teardown()

    # ---- observation helpers (read stored records only) ----

    def record(self) -> dict:
        return self.holder._read("room") or {"totals": None, "placed": [], "ended": []}

    def stored(self, sender: str, hold_id: str) -> dict | None:
        return next(
            (p for p in self.record()["placed"] if p["sender"] == sender and p["hold_id"] == hold_id),
            None,
        )

    def path_of(self, sender: str, hold_id: str) -> Path | None:
        p = self.stored(sender, hold_id)
        if not p or "file" not in p:
            return None
        return self.holder.folder / f"{p['file']}.sealed"

    def uploadable(self) -> list[Placed]:
        return [
            p
            for p in self.placements
            if p.state in ("reserved", "partial")
            and self.stored(p.sender, p.hold_id) is not None
            and "deleting" not in (self.stored(p.sender, p.hold_id) or {})
        ]

    def uploaded_ready(self) -> list[Placed]:
        return [
            p
            for p in self.placements
            if p.uploaded
            and self.stored(p.sender, p.hold_id) is not None
            and "deleting" not in (self.stored(p.sender, p.hold_id) or {})
        ]

    def active(self) -> list[Placed]:
        return [
            p
            for p in self.placements
            if self.stored(p.sender, p.hold_id) is not None
            and "deleting" not in (self.stored(p.sender, p.hold_id) or {})
        ]

    # ---- checks ----

    def check_held_complete(self, p: Placed, reply: dict):
        assert reply.get("state") == "held", "held-complete: reply is not held"
        digest = blake3(p.raw).hexdigest()
        if reply.get("sealed_blake3") != digest:
            raise AssertionError(f"held-complete: sealed_blake3 differs from the file digest for {p.hold_id}")
        stored = self.stored(p.sender, p.hold_id)
        if not stored or "file" not in stored or "evidence" not in stored:
            raise AssertionError(f"held-complete: no stored complete copy for {p.hold_id}")
        path = self.holder.folder / f"{stored['file']}.sealed"
        if not path.exists() or path.read_bytes() != p.raw:
            raise AssertionError(f"held-complete: the file on disk is not the complete sealed file for {p.hold_id}")
        if stored.get("digest") != digest:
            raise AssertionError(f"held-complete: the stored digest is wrong for {p.hold_id}")

    def check_held_removed(self, action: str, allowed: set[str]):
        now = self.clock.wall()
        for p in list(self.held_history):
            stored = self.stored(p.sender, p.hold_id)
            if stored is not None:
                continue
            path = self.path_of(p.sender, p.hold_id)
            lost = path is None or not path.exists()
            if action in allowed or now >= p.expires_at_ms or lost:
                self.held_history.remove(p)
                continue
            raise AssertionError(f"held-removed: {action} removed held placement {p.hold_id} before its deadline")

    def check_budget(self):
        for p in self.placements:
            stored = self.stored(p.sender, p.hold_id)
            if not stored:
                continue
            charge = stored.get("received", 0)
            key = (p.sender, p.hold_id)
            before = self.max_charge.get(key, 0)
            if charge < before:
                raise AssertionError(f"budget-kept: charged bytes fell from {before} to {charge} for {p.hold_id}")
            self.max_charge[key] = max(before, charge)

    def check_lists(self):
        record = self.record()
        totals, ended = record["totals"], record.get("ended", [])
        if not totals:
            return
        limit = totals["placements"]
        known = sum(1 for e in ended if self.trust.paired(e["sender"]))
        strangers = len(ended) - known
        if known > limit or strangers > limit:
            raise AssertionError(
                f"lists-bounded: ended history has {known} known and {strangers} stranger records, limit {limit}"
            )

    def check_sender_due(self):
        for id in list(self.possible_commit):
            due = self.sender.due(id, self.clock.wall())
            if due and due.get("op") == "reserve":
                raise AssertionError(f"no-reserve-after-commit: sender sent reserve for {id}")

    def after(self, action: str, allowed: set[str] | frozenset[str] = frozenset()):
        self.last_action = action
        for p in self.placements:
            p.present = self.stored(p.sender, p.hold_id) is not None
        self.check_held_removed(action, set(allowed))
        self.check_budget()
        self.check_lists()
        self.check_sender_due()

    def holder_call(self, action: str, *args, **kwargs):
        try:
            return self.holder.answer(*args, **kwargs)
        except Exception as e:
            raise AssertionError(f"stuck-isolated: {action} raised {type(e).__name__}: {e}") from e

    # ---- holder rules ----

    @rule(sender=st.sampled_from([S, X]), decided=st.sampled_from(["yes", "yes", "yes", "full", "denied"]))
    def reserve(self, sender, decided):
        self.next_id += 1
        hold_id = f"h{self.next_id}"
        upload_id = f"u{self.next_id}"
        request = {
            "type": holding.TYPE,
            "op": "reserve",
            "hold_id": hold_id,
            "sender": sender,
            "recipient": R,
            "upload_id": upload_id,
            "sealed_bytes": SEALED_BYTES,
            "expires_at_ms": self.clock.wall() + DAY,
            "permission": self.permission[sender],
        }

        async def decide(_):
            return Answer(decided)

        reply, reserved = asyncio.run(
            self.holder_call(
                "reserve",
                request,
                H,
                sender,
                ADDRESS,
                decide,
                lambda: FREE,
                lambda: self.clock.wall(),
            )
        )
        if reply and reply.get("state") == "reserved":
            p = Placed(sender, hold_id, request, reply["expires_at_ms"])
            p.state = "reserved"
            self.placements.append(p)
            self.max_charge[(sender, hold_id)] = 0
        self.after("reserve")

    @precondition(lambda self: bool(self.uploadable()))
    @rule(data=st.data(), partial=st.booleans())
    def upload(self, data, partial):
        eligible = self.uploadable()
        if not eligible:
            return
        p = data.draw(st.sampled_from(eligible))
        stored = self.stored(p.sender, p.hold_id)
        if not stored:
            return
        offset = stored.get("offset", 0)
        marked = {
            "delivery_id": p.upload_id,
            "x-peerdrop-hold": p.hold_id,
            "items": [OFFER_ITEM],
        }
        item = dict(OFFER_ITEM)

        async def go():
            with upload.stage(
                self.holder,
                H,
                p.sender,
                p.request,
                marked,
                lambda: FREE,
                lambda: self.clock.wall(),
            ) as writer:
                if partial and offset == 0:
                    n = max(1, SEALED_BYTES // 2)
                    try:
                        await writer.receive(Header("t", "0", 0, SEALED_BYTES), Stream(RAW[:n]), item, None)
                    except Exception as e:
                        if type(e).__name__ not in ("ItemFailed", "Declined"):
                            raise
                        return
                else:
                    prefix = blake3(RAW[:offset]) if offset else None
                    body = RAW[offset:] + blake3(RAW).digest()
                    await writer.receive(Header("t", "0", offset, SEALED_BYTES - offset), Stream(body), item, prefix)

        try:
            asyncio.run(go())
        except Exception as e:
            raise AssertionError(f"upload failed for {p.hold_id}: {type(e).__name__}: {e}") from e
        after = self.stored(p.sender, p.hold_id)
        if after and "digest" in after:
            p.uploaded = True
            p.state = "partial"
        else:
            p.state = "partial"
        self.after("upload")

    @precondition(lambda self: bool(self.uploadable()))
    @rule(data=st.data())
    def slow_upload(self, data):
        eligible = []
        for p in self.uploadable():
            stored = self.stored(p.sender, p.hold_id)
            if stored is not None and stored.get("offset", 0) == 0 and not p.uploaded:
                eligible.append(p)
        if not eligible:
            return
        p = data.draw(st.sampled_from(eligible))
        marked = {"delivery_id": p.upload_id, "x-peerdrop-hold": p.hold_id, "items": [OFFER_ITEM]}
        item = dict(OFFER_ITEM)
        # 544 bytes in 16-byte reads, 50 s each: 1,700 s > the 900 s idle limit.
        stream = SlowStream(RAW + blake3(RAW).digest(), self.clock, 50_000, 16)

        async def go():
            with upload.stage(
                self.holder,
                H,
                p.sender,
                p.request,
                marked,
                lambda: FREE,
                lambda: self.clock.wall(),
            ) as writer:
                await writer.receive(Header("t", "0", 0, SEALED_BYTES), stream, item, None)

        try:
            asyncio.run(go())
        except Exception as e:
            raise AssertionError(f"slow-upload-kept: slow upload {p.hold_id} failed: {type(e).__name__}: {e}") from e
        after = self.stored(p.sender, p.hold_id)
        if not after or after.get("digest") != blake3(RAW).hexdigest():
            raise AssertionError(f"slow-upload-kept: steady upload {p.hold_id} was deleted as idle")
        p.uploaded = True
        p.state = "partial"
        self.after("slow_upload")

    @precondition(lambda self: bool(self.uploaded_ready()))
    @rule(data=st.data())
    def commit(self, data):
        eligible = self.uploaded_ready()
        if not eligible:
            return
        p = data.draw(st.sampled_from(eligible))
        r = p.request
        permission = hold.read_permission(r["permission"], R)
        ctx = seal.Context(H, p.hold_id, p.upload_id, p.sealed_bytes, p.expires_at_ms, r["permission"])
        c = ctx.digest(permission)
        envelope = b"e" * 560
        digest = blake3(p.raw).hexdigest()
        fields = {
            "upload_id": p.upload_id,
            "sealed_bytes": p.sealed_bytes,
            "expires_at_ms": p.expires_at_ms,
            "context_blake3": c.hex(),
            "sealed_blake3": digest,
            "envelope_blake3": blake3(envelope).hexdigest(),
        }
        proof = hold._sign(self.sender_seed[p.sender], seal.PROOF, fields)
        request = {
            "type": holding.TYPE,
            "op": "commit",
            "hold_id": p.hold_id,
            "sender": p.sender,
            "upload_id": p.upload_id,
            "sealed_blake3": digest,
            "standby": False,
            "envelope": base64.b64encode(envelope).decode(),
            "proof": proof,
        }

        async def yes(_):
            return Answer("yes")

        reply, _ = asyncio.run(
            self.holder_call("commit", request, H, p.sender, ADDRESS, yes, lambda: FREE, lambda: self.clock.wall())
        )
        if reply and reply.get("state") == "held":
            self.check_held_complete(p, reply)
            p.state = "held"
            if p not in self.held_history:
                self.held_history.append(p)
        self.after("commit")

    @precondition(lambda self: bool(self.placements))
    @rule(data=st.data())
    def stop(self, data):
        p = data.draw(st.sampled_from(self.placements))
        if self.stored(p.sender, p.hold_id) is None:
            return
        request = {"type": holding.TYPE, "op": "stop", "hold_id": p.hold_id, "sender": p.sender}

        async def yes(_):
            return Answer("yes")

        reply, _ = asyncio.run(
            self.holder_call("stop", request, H, p.sender, ADDRESS, yes, lambda: FREE, lambda: self.clock.wall())
        )
        if reply and reply.get("state") in ("stopped", "unknown"):
            p.state = reply["state"]
        self.after("stop", {"stop"})

    @precondition(lambda self: bool(self.placements))
    @rule(data=st.data())
    def drop(self, data):
        p = data.draw(st.sampled_from(self.placements))
        if self.stored(p.sender, p.hold_id) is None:
            return
        try:
            self.holder.free(p.sender, p.hold_id)
        except Exception as e:
            raise AssertionError(f"stuck-isolated: drop raised {type(e).__name__}: {e}") from e
        self.after("drop", {"drop"})

    @rule()
    def unpair(self):
        try:
            self.holder.free(S)
        except Exception as e:
            raise AssertionError(f"stuck-isolated: unpair raised {type(e).__name__}: {e}") from e
        self.after("unpair", {"unpair"})

    @rule()
    def switch_holding(self):
        self.holding_on = not self.holding_on
        try:
            self.holder.open(TOTALS if self.holding_on else None)
        except Exception as e:
            raise AssertionError(f"stuck-isolated: holding switch raised {type(e).__name__}: {e}") from e
        self.after("holding", {"holding"})

    @rule()
    def restart(self):
        self.holder = Room(self.holder_home)
        self.holder.trust = self.trust
        self.after("restart")

    @rule(ms=st.sampled_from([1_000, 30_000, 900_000, DAY, 3 * DAY]))
    def advance_time(self, ms):
        self.clock.advance(ms)
        try:
            self.holder.taken(self.clock.wall())
        except Exception as e:
            raise AssertionError(f"stuck-isolated: taken raised {type(e).__name__}: {e}") from e
        self.after("time")

    @rule(offset=st.integers(min_value=-300_000, max_value=2 * DAY))
    def set_clock(self, offset):
        self.clock.set_wall(NOW + offset)
        try:
            self.holder.taken(self.clock.wall())
        except Exception as e:
            raise AssertionError(f"stuck-isolated: taken raised {type(e).__name__}: {e}") from e
        self.after("set_clock")

    @precondition(lambda self: bool(self.placements))
    @rule(data=st.data())
    def lose_file(self, data):
        p = data.draw(st.sampled_from(self.placements))
        path = self.path_of(p.sender, p.hold_id)
        if path is None or not path.is_file():
            return
        path.unlink(missing_ok=True)
        self.after("lose_file", {"lose_file"})

    @precondition(lambda self: bool(self.placements))
    @rule(data=st.data())
    def block_delete(self, data):
        p = data.draw(st.sampled_from(self.placements))
        path = self.path_of(p.sender, p.hold_id)
        if path is None or not path.exists():
            return
        self.proxy.blocked.add(str(path))
        self.after("block_delete")

    @precondition(lambda self: bool(self.proxy.blocked))
    @rule()
    def unblock_delete(self):
        self.proxy.blocked.clear()
        try:
            self.holder.taken(self.clock.wall())
        except Exception as e:
            raise AssertionError(f"stuck-isolated: cleanup raised {type(e).__name__}: {e}") from e
        self.after("unblock", {"unblock"})

    # ---- sender actions (rule 7) ----

    @rule()
    def sender_place(self):
        self.next_sender_id += 1
        with self.source_path.open("rb") as source:
            id = self.sender.place_file(
                S, H, R, VERSION, source, min(self.clock.wall() + DAY, self.clock.wall() + 30 * DAY)
            )
        if id:
            self.sender_placements.append(id)
        self.after("sender_place")

    @precondition(lambda self: bool(self.sender_placements))
    @rule(data=st.data())
    def sender_reserve_reply(self, data):
        id = data.draw(st.sampled_from(self.sender_placements))
        ask = self.sender.due(id, self.clock.wall())
        if not ask or ask.get("op") != "reserve":
            return
        reply = {
            "type": holding.TYPE,
            "op": "reserve",
            "hold_id": id,
            "sender": S,
            "state": "reserved",
            "expires_at_ms": ask["expires_at_ms"],
            "reserve_until_ms": min(ask["expires_at_ms"], self.clock.wall() + room.LASTS),
        }
        self.sender.heard(ask, reply, self.clock.wall())
        self.after("sender_reserve_reply")

    @precondition(lambda self: bool(self.sender_placements))
    @rule(data=st.data())
    def sender_seal(self, data):
        id = data.draw(st.sampled_from(self.sender_placements))
        due = self.sender.due(id, self.clock.wall())
        if not due or due.get("op") != "status":
            return
        with self.source_path.open("rb") as source:
            try:
                self.sender.seal_file(id, S_SEED, VERSION, source, BytesIO())
            except hold.Invalid:
                pass
        self.after("sender_seal")

    @precondition(lambda self: bool(self.sender_placements))
    @rule(data=st.data())
    def sender_commit(self, data):
        id = data.draw(st.sampled_from(self.sender_placements))
        commit = self.sender.commit(id, self.clock.wall())
        if commit:
            self.possible_commit.add(id)
        self.after("sender_commit")

    @precondition(lambda self: bool(self.sender_placements))
    @rule(data=st.data())
    def sender_stop(self, data):
        id = data.draw(st.sampled_from(self.sender_placements))
        try:
            self.sender.stop(id, self.clock.wall())
        except KeyError:
            return
        self.after("sender_stop")

    @rule()
    def sender_restart(self):
        self.sender = Placements(self.sender_home)
        self.after("sender_restart")


TRIALS = settings(
    max_examples=60,
    stateful_step_count=35,
    deadline=None,
    derandomize=True,
    database=None,
    suppress_health_check=[HealthCheck.too_slow, HealthCheck.data_too_large],
)


def test_hold_holder_model(tmp_path, monkeypatch):
    proxy = ClockProxy()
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
    HoldHolderMachine.base_dir = tmp_path
    HoldHolderMachine.shared_proxy = proxy
    run_state_machine_as_test(HoldHolderMachine, settings=TRIALS)
