"""Taking a sealed file from a holder (§11.11): what the recipient does with `present`, and the one offer
that may follow `ready`.

An experiment, off unless a person turns it on with `Peer.holding`.
"""

import asyncio
import errno
import os
import time
from contextlib import suppress
from typing import NamedTuple

from blake3 import blake3
from iroh import iroh_ffi as iroh

from .. import peer as shared
from .. import rules
from ..rules import ItemFailed, Lost
from . import frames, hold, route, seal
from .holding import now_ms
from .offer import acceptable, over_a_cap
from .pause import CROSSING, EVERY, Board, Told
from .room import HOUR, REQUESTS, PerAddress, _reply, check
from .session import race, stalled, stop

READY = 8  # placements of one sender that got `ready` and have no result
A_LOOK = 0.5  # seconds an offer waits: no attempt ends within it, but a look of another process does
IDLE = 15 * 60  # seconds without a new byte, after which one of them counts no more


class Held(NamedTuple):
    """What the app is asked: whether to take this file, that `sender` left with `holder`."""

    sender: str
    holder: str
    name: str
    size: int
    modified_ms: int | None
    expires_at_ms: int
    accepted_before: bool  # so that it need not ask its person again


def _key(verified) -> tuple[str, str]:
    return verified.p.sender, verified.ctx.hold_id


class Pickups:
    """What one recipient takes from holders. The limits for a sender and an address are in memory,
    but for the times that the person said no."""

    def __init__(self, peer):
        self.peer, self.holds = peer, peer.holds
        self._strangers = PerAddress()
        self._hours: dict[str, tuple[int, set]] = {}  # sender -> when its hour began, its placements since
        self._ready: dict[tuple, float] = {}  # placement -> when it got `ready` or its last byte
        self._running = set()  # the placements that a holder sends now
        self._asking = set()  # the senders about which the app is asked now

    def _admitted(self, holder, now) -> bool:
        trust, findable = self.peer.trust, self.peer.route_policy == "auto"
        if trust.revoked(holder):
            return False
        return bool(trust.paired(holder)) or bool(now) and self.holds.admits(holder, findable, now)

    def _authority(self, verified, now) -> bytes | None:
        """The private key for this placement, or None if the permission is not live here. Invalid
        without a clock, after the deadline, and where the person ended the trust (step 6)."""
        if self.peer.trust.revoked(verified.p.sender) or not seal.usable(verified.p.seal_key):
            raise hold.Invalid("trust or key")
        return self.holds._opening_key(verified, now)

    def _allowed(self, verified) -> bytes | None:
        """The private key while all of it still holds, also for this holder."""
        now = now_ms()
        with suppress(hold.Invalid):
            if self._admitted(verified.ctx.holder, now):
                return self._authority(verified, now)
        return None

    async def _until_ended(self, verified):
        """Returns once the permission, the trust or the time of this placement is over."""
        while self._allowed(verified):
            await asyncio.sleep(1)

    def _settle(self, verified, outcome, now, again=False) -> dict:
        result = self.holds.settle(self.peer.store.secret_key(), verified, outcome, now, again=again)
        self._ready.pop(_key(verified), None)
        record = self.holds._binding(verified)[1]
        if "delivery" in record:  # nothing goes on from a cut attempt; the partial goes with the others
            self.peer.store.remove("segments", [verified.p.sender, record["delivery"], record["item"]])
        return result

    async def answer(self, request, asker, address, clock=now_ms) -> tuple[dict | None, seal.Verified | None]:
        """The reply to `present` of the holder `asker`, and what its offer has to fit after `ready`;
        or the reply to `status` of a sender whose result is here. None: this has nothing to say."""
        if request["op"] not in ("present", "status"):
            return None, None
        check(request)
        if request["op"] == "status":
            result = self.holds.result(asker, request["hold_id"]) if request["sender"] == asker else None
            return result and _reply(request, "ended") | {"result": result}, None
        try:
            verified, state = await self._present(request, asker, address, clock)
        except (hold.Invalid, OSError):  # also a result that could not be stored
            return None, None
        if isinstance(state, dict):
            return _reply(request, "ended") | {"result": state}, None
        return state and _reply(request, state), verified if state == "ready" else None

    async def _present(self, request, holder, address, clock) -> tuple:
        """The steps of §11.11 in their order. A result, `later`, `ready`, or None for no reply."""
        peer, now = self.peer, clock()
        if not self._admitted(holder, now):
            return None, None
        if not peer.trust.paired(holder) and not self._strangers.may_ask(address, now):
            return None, "later"
        evidence = {k: request[k] for k in ("proof", "envelope")}
        names = request["hold_id"], request["sender"]
        verified = seal.verify(peer.id, holder, *names, request["permission"], evidence)
        record = self.holds._binding(verified)[1]
        if "result" in record:
            return verified, record["result"]
        if _key(verified) in self._running:
            return verified, "later"
        if await self._saved(verified.p.sender, record):
            return verified, self._settle(verified, "saved", clock())
        # That may have taken a while, but nothing from here on waits.
        if _key(verified) in self._running:
            return verified, "later"
        now = clock()
        private = self._authority(verified, now)
        if not self._looks_at(verified, now):  # before the signature, so that no sender fills this disk
            return verified, "later"
        if not private:
            return verified, self._settle(verified, "withdrawn", now)
        return verified, "ready" if self._fits(verified, now) else "later"

    async def _saved(self, sender, record) -> bool:
        """Whether the records and the disk prove that the file of this placement was saved (§9.3)."""
        if "delivery" not in record:
            return False
        await self.peer._recover_one(sender, record["delivery"])
        known, results = self.peer._remembered(sender, record["delivery"])
        if known.get("place") == "fetch" or results.get(record["item"], {}).get("status") not in shared.FINAL:
            return False
        return known["items"][record["item"]][1] == record["blake3"]

    def _looks_at(self, verified, now) -> bool:
        """Counts this placement in the hour of its sender. False if there were too many others."""
        key, sender = _key(verified), verified.p.sender
        since, seen = self._hours.get(sender, (0, set()))
        if not since <= now < since + HOUR:
            since, seen = self._hours[sender] = now, set()
        if key not in seen and len(seen) >= REQUESTS:
            return False
        seen.add(key)
        return True

    def _fits(self, verified, now) -> bool:
        """Whether the limits for this sender have room for one more, and counts it."""
        key, sender = _key(verified), verified.p.sender
        self._ready = {k: at for k, at in self._ready.items() if time.monotonic() - at < IDLE}
        if key not in self._ready and sum(k[0] == sender for k in self._ready) >= READY:
            return False
        if self.holds.declined_out(sender, now):
            return False
        self._ready.setdefault(key, time.monotonic())
        return True

    # --- The offer after `ready` ---

    async def take(self, serving, offer, verified) -> tuple[bool, str | None]:
        """Answers the offer that `ready` allowed. Like `Serving.operate`."""
        peer, limits = self.peer, serving.limits
        if offer["items"][0]["size"] != verified.ctx.sealed_bytes:
            return False, "unauthorized"
        if over_a_cap(offer["items"], limits):
            return False, "too_large"
        if not await route.reached(serving.conn, route.CONTROL_PATH, serving.negotiated.routes.payload_on):
            return False, "route_policy"
        key, private = _key(verified), self._allowed(verified)
        if not private:
            return False, "unauthorized"
        if key in self._running or not peer.inbox:
            return False, "busy"
        try:
            opened = seal.open_envelope(verified, private)
            if "result" in self.holds._binding(verified)[1]:
                return False, "busy"  # another session was faster, and the next `present` gets it
        except hold.Invalid:
            return False, "unauthorized"
        peer.inbox.mkdir(parents=True, exist_ok=True)
        root = peer.inbox.resolve()
        name = opened[2].name
        # No word on what is in the envelope, also not that this system can't write the name.
        if (
            not acceptable({"kind": "file", "path": name}, limits)
            or os.name == "nt"
            and rules.too_long(str(root), name)
        ):
            return False, "unauthorized"
        where = verified.p.sender, opened[2].delivery_id
        lock = peer._lock(*where)
        if lock.locked():
            return False, "busy"
        taking = Taking(self, serving, offer, verified, opened, root)
        self._running.add(key)
        try:
            try:
                async with asyncio.timeout(A_LOOK):
                    await lock.acquire()
            except (TimeoutError, rules.Declined):
                return False, "busy"
            try:
                await peer._reconcile(*where)
                try:
                    reason = await taking.run()
                finally:
                    await peer._reconcile(*where)
            finally:
                lock.release()
        finally:
            self._running.discard(key)
        # From here on `present` finds the result: the holder asks as soon as it hears the end.
        if not (result := taking.result):
            return False, reason
        if taking.ended:
            await serving.control.say({"type": "cancel", "transfer_id": offer["transfer_id"], "reason": taking.ended})
        await serving._tell(offer, {"0": {"id": "0"} | result}, taking.event)
        return result["status"] == "saved", None


class Taking:
    """One attempt to take a held file, under the record of the delivery that it is a copy of, as if its
    sender had offered this one file (§9.4)."""

    def __init__(self, pickups, serving, offer, verified, opened, root):
        self.pickups, self.peer, self.serving, self.offer = pickups, pickups.peer, serving, offer
        self.verified, self.root = verified, root
        self.secret, self.digest, original = opened
        self.modified_ms = original.modified_ms
        self.size = seal.original(verified.ctx.sealed_bytes)
        self.id = original.item_id
        self.item = {"id": self.id, "kind": "file", "path": original.name, "size": self.size}
        if self.modified_ms is not None:
            self.item["modified_ms"] = self.modified_ms
        self.delivery = [verified.p.sender, original.delivery_id]
        self.partial = self.peer._partial(root, *self.delivery, self.item)
        self.result = None  # how the sealed bytes went, for the holder
        self.ended = None  # why this side cancelled
        self.event = None
        self.moved = 0  # changes whenever something arrives
        self.segments = 0  # whole ones of B bytes that are there and right
        # Of the ciphertext and the plaintext up to there.
        self.sealed, self.plain = blake3(), blake3()

    async def run(self) -> str | None:
        """Why the offer is declined, or None if `result` says how it ended or nobody is left to hear."""
        peer, verified = self.peer, self.verified
        marks = {self.id: [rules.item_digest(self.item), self.digest.hex()]}
        known, before = peer._remembered(*self.delivery)
        if known:
            if not peer._same_delivery(known, "none", marks) or self.id in known.get("dropped", ()):
                return "unauthorized"
            if before.get(self.id, {}).get("status") in shared.FINAL:
                if known["items"][self.id][1] != self.digest.hex():
                    return "unauthorized"  # saved by a peer that noted no digest: this can't be proved
                self._sign("saved")
                self.result = {"status": "saved"}
                return None
        if self.pickups.holds.has_refused(*self.delivery, rules.item_digest(self.item), now_ms()):
            if not self.pickups._allowed(verified):
                return "unauthorized"
            return "user_declined" if self._sign("declined", again=True) else "busy"
        if self.size > (2**64 - 1 if peer.max_bytes is None else peer.max_bytes):
            return "too_large"
        peer._prune_partials(self.root)
        if not self._fits(bool(known)):
            return "storage_full"
        if reason := await self._ask(bool(known)):
            return reason
        peer._retry(*self.delivery, known)
        if known:
            await self._look()
        held = {self.id: self.size - self._here()}
        if not peer._fits(self.root, held):
            return "storage_full"
        if not self.pickups._allowed(verified):  # the answer and the disk may have taken a while
            return "unauthorized"
        try:
            original = {"delivery": self.delivery[1], "item": self.id, "blake3": self.digest.hex()}
            self.pickups.holds.bind(verified, now_ms(), **original)
            if not known:
                peer._remember(*self.delivery, "none", marks)
        except hold.Invalid:
            return "unauthorized"
        except rules.Declined as e:
            return e.reason
        except OSError:  # nothing is accepted that a retry would not find again
            return "busy"
        peer.let_in(self.serving.conn)
        peer._room_held[self] = self.root.stat().st_dev, held
        try:
            self.result = await self._receive(held)
        finally:
            del peer._room_held[self]
            if self.result and self.result.get("reason") != "not_received" and self.result["status"] != "paused":
                self._drop()
            with suppress(OSError):  # others are in there, or it is gone
                (self.root / rules.PARTIALS).rmdir()
        if self.result and self.result["status"] != "saved":  # as for an offer of the sender itself
            peer.store.append("deliveries", self.delivery, {"id": self.id} | self.result)
        return None

    async def _ask(self, before) -> str | None:
        """Asks the app. Returns why the offer is declined, or None for a yes. A no is signed first."""
        peer, pickups, verified, serving = self.peer, self.pickups, self.verified, self.serving
        sender = verified.p.sender
        if not peer.held or sender in pickups._asking:
            return "busy"
        ctx, item = verified.ctx, self.item
        question = Held(sender, ctx.holder, item["path"], self.size, self.modified_ms, ctx.expires_at_ms, before)
        pickups._asking.add(sender)
        try:
            who, answer = await race(
                gone=serving._cancelled(self.offer),
                over=pickups._until_ended(verified),
                answer=peer.held(question),
                never=serving._refuse_streams(),
                stopped=peer.cancelled.wait(),
                late=asyncio.sleep(frames.ANSWER),
            )
        finally:
            pickups._asking.discard(sender)
        if who == "gone":
            raise Lost  # taken back, and not answered (§6.7, rule 4)
        if who == "late":
            return "no_answer"
        if who == "over" or not pickups._allowed(verified):
            return "unauthorized"
        if who == "stopped" or answer not in ("yes", "no"):
            return "busy"
        if answer == "no":
            with suppress(OSError):  # then another copy is a question again
                pickups.holds.note_answer(*self.delivery, rules.item_digest(item), False)
            return "user_declined" if self._sign("declined") else "busy"
        return None

    def _sign(self, outcome, again=False) -> bool:
        """Whether the result is on the disk. If not, the next `present` finds out again."""
        with suppress(OSError, hold.Invalid):
            self.pickups._settle(self.verified, outcome, now_ms(), again)
            return True
        return False

    # --- What an earlier attempt left ---

    def _here(self) -> int:
        """Bytes of the partial that are on the disk and that this attempt does not write again."""
        try:
            return min(self.segments * seal.B, shared.on_disk(self.partial))
        except OSError:
            return 0

    def _fits(self, known) -> bool:
        """Whether there is room, before anybody is asked. `_look` says how much of it is needed."""
        try:
            here = shared.on_disk(self.partial) if known else 0
        except OSError:
            here = 0
        return self.peer._fits(self.root, {self.id: max(0, self.size - here)})

    def _digests(self) -> list:
        """Of each whole segment of the plaintext that was written for this very placement."""
        out, context = [], None
        for line in self.peer.store.read("segments", [*self.delivery, self.id]):
            if isinstance(line, dict):  # an attempt began, and kept so many
                context, out = line["context"], out[: line["kept"]]
            else:
                out.append(line)
        return out if context == self.verified.c.hex() else []

    async def _look(self):
        """Compares the partial with its digests, and seals the same bytes again for the digest that the
        holder needs. It never seals a byte that it did not compare."""
        digests, board = self._digests(), Board(self.offer["transfer_id"])
        length = len(digests) * (seal.B + seal.TAG)

        def compare():
            with suppress(OSError, ValueError), open(self.partial, "rb") as f:
                for i, digest in enumerate(digests):
                    data = f.read(seal.B)
                    if len(data) != seal.B or blake3(data).hexdigest() != digest:
                        return
                    self.sealed.update(seal._segment(self.secret, self.verified.c, self.size, i, data))
                    self.plain.update(data)
                    self.segments += 1
                    board.hashed("0", length, self.segments * (seal.B + seal.TAG))

        work = asyncio.create_task(asyncio.to_thread(compare))
        while not (await asyncio.wait({work}, timeout=EVERY))[0]:
            await self.serving.control.advise(board)
        work.result()

    def _drop(self):
        with suppress(OSError):  # in use still; `_prune_partials` tries again
            self.partial.unlink(missing_ok=True)
        self.peer.store.remove("segments", [*self.delivery, self.id])

    # --- The bytes ---

    async def _receive(self, held) -> dict | None:
        """How the sealed bytes went, or None if the holder is gone."""
        serving, transfer = self.serving, self.offer["transfer_id"]
        offset = self.segments * (seal.B + seal.TAG)
        want: dict = {"id": "0"}
        if offset:
            want |= {"offset": offset, "prefix_blake3": self.sealed.hexdigest()}
        serving.offered, serving.told = {"0"}, Told({"0": offset} if offset else {})
        wishes = self.peer._wishes()
        await serving._say_all({"type": "accept", "transfer_id": transfer}, [want], self.offer)
        try:
            who, end = await race(
                data=self._take(offset, held),
                word=serving._word(self.offer),
                over=self.pickups._until_ended(self.verified),
                wish=wishes.until(lambda: wishes.halt() == "cancel"),
                route=route.lost(serving.conn, serving.negotiated.routes.payload_on),
                silent=stalled(
                    lambda: self.moved,
                    lambda: serving.told.total,
                    lambda: frames.HASHING if offset and not self.moved else frames.DATA,
                ),
            )
        except ItemFailed as e:
            return {"status": "failed", "reason": e.reason}
        except OSError as e:
            return {"status": "failed", "reason": "storage_full" if e.errno == errno.ENOSPC else "not_saved"}
        if who == "data" and end:
            return {"status": "saved"}
        if who == "word":
            return {"status": "cancelled" if end.halt == "cancel" else "paused"}
        if who in ("data", "over", "wish"):
            self.ended = "user_cancelled" if now_ms() < self.verified.ctx.expires_at_ms else "timeout"
            return {"status": "cancelled"}
        return None

    async def _take(self, offset, held) -> bool:
        """Takes the one stream, and saves the file. It raises for one that is not the file. False if
        this peer may not save it any more."""
        while True:
            header, stream = await self.serving.streams.next()
            if (header.mode, header.item) == (0, "0"):
                break
            await stop(stream)
        z = self.verified.ctx.sealed_bytes
        try:
            if header.zstd or header.offset not in (0, offset) or header.body_len != z - header.offset:
                raise ItemFailed("not_received")
            if not header.offset:  # the old part goes, if there was one
                self.segments, self.sealed, self.plain = 0, blake3(), blake3()
                self._drop()
                held[self.id] = self.size
            shared.partials_in(self.root)
            start = {"context": self.verified.c.hex(), "kept": self.segments}
            self.peer.store.append("segments", [*self.delivery, self.id], start)
            with open(self.partial, "r+b" if self.segments else "wb", buffering=0) as f:
                f.truncate(self.segments * seal.B)
                f.seek(self.segments * seal.B)
                incoming = self._incoming(held)
                write = self._opener(self.peer._writer(f, incoming, self.item))
                sealed = {"size": z, "blake3": self.verified.t.hex()}
                await rules.read_file_body(stream.read, header.body_len, sealed, header.offset, self.sealed, write)
                if self.plain.digest() != self.digest:
                    raise ItemFailed("hash_mismatch")
                await shared.to_disk(lambda: os.fsync(f.fileno()), self.partial)
        except (ItemFailed, iroh.IrohError) as e:
            if self.serving.conn.close_reason() is not None:
                raise Lost from e
            reason = getattr(e, "reason", "not_received")
            await stop(stream)
            if reason == "not_received":
                # The reset of a stream can overtake the word that says why, which ends this.
                await asyncio.sleep(CROSSING)
            raise ItemFailed(reason) from None
        await stop(stream)
        # Nothing from here on waits, so nothing can come between these checks and the name.
        if not self.pickups._allowed(self.verified):
            return False
        digest = self.digest.hex()
        self.peer._move(self.partial, self.root, self.item["path"], self.peer._intend(incoming, self.id, digest))
        incoming.settle(self.id, "saved")
        self._sign("saved")
        return True

    def _opener(self, save):
        """Takes the sealed bytes as they come, and hands on only what its tag proved."""
        waiting, i, n = bytearray(), self.segments, seal.count(self.size)

        def write(data):
            nonlocal i
            waiting.extend(data)
            while i < n and len(waiting) >= (length := min(seal.B, self.size - i * seal.B) + seal.TAG):
                try:
                    plain = seal.open_segment(self.secret, self.verified, i, bytes(waiting[:length]))
                except hold.Invalid:
                    raise ItemFailed("hash_mismatch") from None
                del waiting[:length]
                save(plain)
                self.plain.update(plain)
                if len(plain) == seal.B:
                    self.peer.store.append("segments", [*self.delivery, self.id], blake3(plain).hexdigest())
                i += 1
            self.moved += 1
            self.pickups._ready[_key(self.verified)] = time.monotonic()

        return write

    def _incoming(self, held) -> "shared.Incoming":
        def settle(id, status):
            line = {"id": id, "status": status, "blake3": self.digest.hex()}
            self.peer.store.append("deliveries", self.delivery, line)
            self.peer.store.remove("segments", [*self.delivery, id])
            self.event = {
                "event": "received", "from": self.delivery[0], "holder": self.verified.ctx.holder,
                "into": str(self.root), "delivery_id": self.delivery[1],
            }  # fmt: skip

        files, partials = {self.id: self.item}, {self.id: self.partial}
        names = {self.id: self.item["path"]}
        transfer = self.offer["transfer_id"]
        return shared.Incoming(transfer, self.root, files, partials, {}, names, held, 0, settle, self.delivery)
