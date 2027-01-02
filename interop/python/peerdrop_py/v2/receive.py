"""The side that was connected to: greets, and receives what is offered (§6.2, §7.3)."""

import asyncio
import errno
import os
from collections.abc import Callable
from contextlib import suppress
from dataclasses import dataclass, replace
from pathlib import Path

from blake3 import blake3
from iroh import iroh_ffi as iroh

from .. import peer as shared
from .. import rules
from ..rules import UNKNOWN_LENGTH, Declined, ItemFailed, Lost, Malformed
from . import bao, batch, capability, frames, hello, meet, packed, pair, preview, route, share
from . import token as proofs
from .fetch import Fetch, outboard_of
from .manifest import Intake, Invalid, answer
from .negotiated import Negotiated
from .offer import acceptable, contradicts_itself, over_a_cap
from .pause import CROSSING, EVERY, Board, Stop, Stops, Told, heard
from .persistent import Session
from .session import Control, Streams, race, refuse_others, stalled, stop
from .trust import Asked, Running

TURN = 40  # seconds that an attempt waits for an earlier one, whose end takes 30 to notice
KEPT = 4  # paged offers that broke off
MOST_BYTES = 128 * 1024 * 1024  # of one of them
OFFERS = 64  # the most of one connection; each one can cost a question


class NotCovered(Exception):
    """A receive grant ended before `accept` left: the person is asked about the same offer."""

    def __init__(self, why):
        super().__init__(why)
        self.why = why


def unpacks(header):
    """What reads the body of this stream, if it is packed (§11.6)."""
    return packed.unpack if header.zstd else None


async def serve(peer, conn):
    """Serves one connection for `peer`, a `peerdrop_py.peer.Peer`."""
    async with asyncio.timeout(frames.FIRST_MESSAGE):
        control = Control(await conn.accept_bi())
    serving = Serving(peer, conn, control, None)
    others = first = None
    try:
        negotiated = await serving.greet()
        if negotiated and negotiated.has("multi_transfer"):
            over, first = await serving.first()
            if not over:
                session = Session(peer, conn, control, negotiated, False, serving.number)
                await peer.connected(session, first)
                return
        elif negotiated:
            others = asyncio.create_task(refuse_others(conn))
            serving.streams = Streams(conn)
            await serving.single()
        await control.finish()
        # The last message must arrive before the connection goes.
        with suppress(TimeoutError):
            async with asyncio.timeout(5):
                await conn.closed()
    except Malformed:
        conn.close(frames.PROTOCOL_ERROR, b"protocol error")
        raise
    finally:
        if others:
            others.cancel()
        if serving.streams:
            serving.streams.drop()
        control.drop()


def opens(message) -> str:
    """The id of the operation that this message starts."""
    if message["type"] not in ("offer", "fetch") or message.get("page_index"):
        raise Malformed("this starts nothing")
    return message["transfer_id"]


def _marks(offer):
    return {i["id"]: [rules.item_digest(i), i.get("blake3")] for i in offer["items"]}


def what_is_here(items, known, before) -> tuple[dict, dict] | None:
    """What earlier attempts saved of `items`: the results that stand, and for each file whose
    sender must first show that it is still the same, the digest it was saved with.

    None when it has no way to show it. Size and time do not (§9.4).
    """
    settled, prove = {}, {}
    for item in items:
        id, result = item["id"], before.get(item["id"], {})
        if id in known.get("dropped", ()):
            settled[id] = {"id": id, "status": "cancelled"}
            continue
        if result.get("status") not in shared.FINAL:
            continue
        digest = known["items"][id][1]
        if item["kind"] != "file" or item.get("size") == 0 or digest and "blake3" in item:
            settled[id] = result
        elif digest and "size" in item and item.get("seekable", True):
            prove[id] = digest
        else:
            return None
    return settled, prove


@dataclass(frozen=True)
class Answering:
    """What stays the same while one offer is answered. `prove`: the digests of files that an
    earlier attempt saved and that the sender must show to be the same. `settled`: results that
    stand. `spend` runs before `accept` leaves, and `over` ends it. `grant`: the receive grant that
    covers it, if no person answered."""

    offer: dict
    root: Path
    delivery: str
    settled: dict
    prove: dict
    spend: Callable
    over: asyncio.Event
    token: str | None
    grant: Running | None = None


def delivery_status(peer, from_id, delivery, limits) -> list[dict]:
    """The answer to a `delivery_check` of `from_id` (§9.5), a message for each page."""
    head = {"type": "delivery_status", "delivery_id": delivery}
    if peer._runs(from_id, delivery):
        return [head | {"state": "active"}]
    known, results = peer._remembered(from_id, delivery)
    if not known:
        return [head | {"state": "unknown"}]
    ends = [results.get(id, {"id": id, "status": "unknown"}) for id in sorted(known["items"])]
    return answer(head | {"state": "ended"}, ends, delivery, known.get("snapshot"), limits)


async def tell_status(peer, control, from_id, message):
    """Answers a `delivery_check`. Any peer may ask, and hears only of what it sent itself."""
    delivery = message["delivery_id"]
    await peer._recover_one(from_id, delivery)
    for page in delivery_status(peer, from_id, delivery, control.negotiated.limits):
        await control.say(page)


class Serving:
    def __init__(self, peer, conn, control, streams):
        self.peer, self.conn, self.control, self.streams = peer, conn, control, streams
        self.from_id = conn.remote_id().to_bytes().hex()
        self.moved = 0  # changes whenever something arrives
        # What the people may compare, once the other peer proved that it knows a code (§11.2).
        self.number = None
        self.initiator = False  # whether this side connected, which a proof covers (§8.3)
        self.wishes = None  # what stops only this transfer, from this side
        self.paired = None  # what is kept of the sender, if it is paired (§11.3)
        # Where to, and async (offer) -> the person's answer, for what this side fetched (§6.9).
        self.into, self.ask = None, peer.ask
        self.stops, self.results = Stops(), None  # how the items ended, once the sender hears it
        self.previews = preview.Budget()  # what this connection may still see of pictures (§11.5)
        # (items) -> the ids to see previews of before `ask`, in a fetch with x-preview (§11.5)
        self.previews_of = None

    def agreed(self, negotiated):
        """Both hellos are over, and made this."""
        self.negotiated, self.limits = negotiated, negotiated.limits

    async def greet(self) -> Negotiated | None:
        """None when the session is over already."""
        first = await self.control.hear(frames.FIRST_MESSAGE)
        if first["type"] == "probe":
            visible = self.peer.trust.paired(self.from_id) or (
                self.peer.inbox and await self.peer.open_to(self.from_id, self.conn, unlisted=shared.NO_PATH)
            )
            if visible:
                return await self.control.say(hello.profile_of(self.peer.about))
            return await self.control.say({"type": "refused", "reason": "not_discoverable"})
        if first["type"] != "hello":
            raise Malformed("no hello")
        no_route = {"type": "decline", "reason": "route_policy"}
        # Without labels: who wants them sends a probe (§4.1).
        ours = hello.ours(
            route_policy=self.peer.route_policy,
            compress=self.peer.compress,
            small_batch=self.peer.small_batch,
        )
        if self.peer.short_code:
            ours = meet.greeting(ours)
        if self.peer.pairing:
            ours = meet.greeting(ours, capability.X_PAKE_PAIR)
        if self.peer.previews:
            ours["capabilities"] = [*ours["capabilities"], capability.X_PREVIEW]
        ours["capabilities"] += capability.metadata(self.peer.metadata)
        if self.peer.holding:
            ours["capabilities"].append(capability.X_PEERDROP_HOLD)
        negotiated = Negotiated(self.from_id, ours, first)
        if not await route.reached(self.conn, route.CONTROL_PATH, negotiated.routes.control_on):
            return await self.control.say(no_route)
        await self.control.say(ours)
        self.agreed(negotiated)
        self.control.greeted(negotiated)
        return negotiated

    async def first(self) -> tuple:
        """Runs the experiments of §11: only the first thing after the hellos may start one, and
        once. Returns whether the session is over, and what came first if that was something else:
        a message on stream 0, or the control stream of an operation."""
        negotiated, peer, control = self.negotiated, self.peer, self.control
        may_pair = negotiated.has(capability.X_PAKE_PAIR)
        if not may_pair and not negotiated.has(capability.X_SHORT_CODE):
            return False, None
        persistent = negotiated.has("multi_transfer")
        # Only a session of one transfer may start with an `offer` here (§3.1).
        works = {"message": self._heard(lists=not persistent)}
        if persistent:
            works["stream"] = self.conn.accept_bi()
        who, message = await race(**works)
        if who == "stream":
            return False, Control(message)
        unauthorized = {"type": "decline", "reason": "unauthorized"}
        if not message:
            return True, None
        if message["type"] == "x-pake-share":
            met = await meet.answer(control, peer.codes, peer.id, negotiated, message)
            if not met:
                await control.say(unauthorized)
                return True, None
            extension, self.number = met
            peer.let_in(self.conn)
            if extension == capability.X_PAKE_PAIR:
                await pair.answer(peer, self.conn, control, self.number)
                return True, None
            peer.report({"event": "met", "from": self.from_id, "number": self.number})
            return False, None
        if message["type"] == "x-pair" and may_pair:
            # Where a code is asked for, nobody gets around it.
            if peer.pairing == "qr":
                challenge = negotiated.ours.get("challenge")
                await pair.answer(peer, self.conn, control, None, message, challenge)
            else:
                await control.say(unauthorized)
            return True, None
        if persistent:
            raise Malformed("stream 0 holds the hellos and nothing more")
        return False, message

    async def _heard(self, lists=True) -> dict | None:
        """The next message outside a transfer. None once the other peer said all it had to, or
        fell silent."""
        self.control.lists = lists
        try:
            return await self.control.hear(frames.FIRST_MESSAGE)
        except Lost:
            return None

    async def single(self):
        """A session that carries one transfer, on control stream 0 (§4.2)."""
        over, first = await self.first()
        seen, last, last_paged, checks = set(), None, None, 0
        while not over and len(seen) + checks < OFFERS:
            message, first = first or await self._heard(), None
            if not message:
                return
            if message["type"] == "delivery_check":
                checks += 1
                await tell_status(self.peer, self.control, self.from_id, message)
                continue
            transfer = message.get("transfer_id")
            if message["type"] in ("cancel", "progress") and transfer == last:
                continue  # late word on what was just declined (§6.2)
            if message["type"] == "offer" and message.get("page_index") and transfer == last_paged:
                continue  # pipelined page that crossed a decline (§6.5)
            if opens(message) in seen:
                raise Malformed("an old one")
            seen.add(transfer)
            last = transfer
            is_paged = message["type"] == "offer" and "manifest" in message
            over, reason = await self.operate(message)
            if message["type"] == "offer":
                self.number = None  # a spoken code invites the first offer alone (§11.2)
            if reason:
                last_paged = transfer if is_paged else None
                self.peer.report({"event": "declined", "from": self.from_id, "reason": reason})
                no = {"type": "decline", "transfer_id": transfer, "reason": reason}
                await self.control.say(no)
            else:
                last_paged = None

    async def operate(self, message) -> tuple[bool, str | None]:
        """Runs the operation that `message` starts. Returns whether it ran to its end, and why it
        is declined. Neither: the other peer took nothing of a share."""
        reason = None
        if message["type"] == "fetch":
            try:
                return await share.answer(self, message), None
            except Declined as e:
                return False, e.reason
        if "manifest" in message:
            message, reason = await self._pages(message)
        if message:
            self.control.lists = False
            reason = await self._offer(message)
        return not reason, reason

    def _known_without_token(self, offer, delivery) -> bool:
        """Check a retry against the items already in hand, then check again under the delivery lock (§9.4)."""
        if self.number or self.paired or self.into:
            return True
        known, _ = self.peer._remembered(self.from_id, delivery)
        manifest = offer.get("manifest", {})
        if not known or (manifest and manifest["total_items"] != len(known["items"])):
            return False
        return self.peer._same_delivery(known, "none", _marks(offer), manifest.get("snapshot_blake3"))

    async def _pages(self, page) -> tuple[dict | None, str | None]:
        """Takes an offer in pages, which starts with `page`. Returns the whole of it, or why it is
        declined, or neither when the sender is gone."""
        token, _, reason = await self._refused(page)
        if reason:
            return None, reason
        manifest, transfer = page["manifest"], page["transfer_id"]
        most = self.limits.get("max_transfer_bytes", UNKNOWN_LENGTH)
        if manifest["total_items"] > self.limits["max_total_items"] or manifest["total_bytes"] > most:
            return None, "too_large"
        offer = {k: v for k, v in page.items() if k not in ("page_index", "first_item")}
        store, total = self.peer.store, manifest["total_items"]
        delivery = page.get("delivery_id", transfer)
        key = [self.from_id, delivery, manifest["snapshot_blake3"], total]
        # A stranger's pages are kept only while it sends them (#60).
        stranger = not (token or self._known_without_token(page, delivery))
        if not token and not stranger:
            self.peer.let_in(self.conn)
        lock = self.peer._lock(*key, kind="manifests")
        if self.peer._manifests.locked():
            return None, "busy"
        try:  # an attempt that broke off may not have noticed yet
            async with asyncio.timeout(TURN):
                await lock.acquire()
        except (TimeoutError, Declined):
            return None, "busy"
        try:
            async with self.peer._manifests:
                store.prune("manifests", KEPT)
                try:
                    intake = Intake(manifest)
                    for first, items in store.read("manifests", key):
                        intake.kept(first, items)
                except Invalid:
                    store.remove("manifests", key)
                    intake = Intake(manifest)
                reason = None
                try:
                    while page:
                        held = intake.held
                        if new := intake.page(page):
                            store.append("manifests", key, [held, new])
                        if store.file("manifests", key).stat().st_size > MOST_BYTES:
                            reason = "too_large"
                            break
                        if intake.whole():
                            intake.finish()
                            offer["items"] = [i for _, p in store.read("manifests", key) for i in p]
                            if len(offer["items"]) != total or contradicts_itself(offer["items"]):
                                raise Invalid
                        ack = {"type": "manifest_ack", "transfer_id": transfer}
                        ack |= {"page_index": page.get("page_index", 0), "next_item": intake.held}
                        await self.control.say(ack)
                        if intake.whole():
                            break
                        page = await self._next_page(transfer)
                except (Lost, asyncio.CancelledError) as e:
                    if stranger and not self.peer.stopped_here(self.conn, e):
                        store.remove("manifests", key)
                    if isinstance(e, asyncio.CancelledError):
                        raise
                    return None, None  # a retry goes on from what is in the store
                except Invalid:
                    reason = "manifest_invalid"
                store.remove("manifests", key)
                return (offer if page and not reason else None), reason
        finally:
            lock.release()

    async def _next_page(self, transfer) -> dict | None:
        """The next page, or None when the sender cancels."""
        while True:
            message = await self.control.hear(frames.DATA)
            if message.get("transfer_id") != transfer:
                raise Malformed("another transfer")
            if message["type"] == "offer" and "manifest" not in message:
                return message
            if message["type"] == "cancel":
                return None
            if message["type"] != "progress":
                raise Malformed("not a page")

    async def _refused(self, offer) -> tuple:
        """The id and the record of the token that lets `offer` in, if one does, and why nothing
        does. Of an offer in pages, the first one is enough (§6.5)."""
        peer, token, record = self.peer, None, None
        if self.into:  # this side asked for it
            return None, None, None
        if "auth" in offer:
            try:
                token, record = await self._check_proof(offer)
            except Declined as e:
                return None, None, e.reason
        elif not peer.inbox or not peer.ask:
            return None, None, "unauthorized"
        self.paired = peer.trust.paired(self.from_id)
        # A token and a pairing each let a peer in by itself (§11.3).
        if not (
            token or self.number or self.paired or await peer.open_to(self.from_id, self.conn, unlisted=shared.NO_PATH)
        ):
            return None, None, "unauthorized"
        return token, record, None

    async def upload(self, offer, grant):
        """A private §11.11 upload does not use the inbox or delivery history."""
        from .upload import stage

        if not grant:
            return False, "unauthorized"
        # As for any offer, and before anything is on disk (§4.5, §5.2).
        if over_a_cap(offer["items"], self.limits):
            return False, "too_large"
        if not await route.reached(self.conn, route.CONTROL_PATH, self.negotiated.routes.payload_on):
            return False, "route_policy"
        transfer = offer["transfer_id"]
        try:
            with stage(self.peer.room, self.peer.id, self.from_id, grant, offer, self.peer.hold_free) as upload:
                self.peer.let_in(self.conn)
                have = upload.offset
                want = {"id": "0"}
                prefix = None
                if have:
                    prefix = await self._hash(Board(transfer), "0", upload.path, have)
                    want.update(offset=have, prefix_blake3=prefix.hexdigest())
                self.offered = {"0"}
                self.told = Told({"0": have} if have else {})
                await self._say_all({"type": "accept", "transfer_id": transfer}, [want], offer)

                async def take():
                    header, stream = await upload.header(self.streams)
                    try:
                        await upload.receive(header, stream, offer["items"][0], prefix)
                    finally:
                        await stop(stream)

                who, _ = await race(
                    data=take(),
                    cancel=self._word(offer),
                    route=route.lost(self.conn, self.negotiated.routes.payload_on),
                    silent=stalled(
                        lambda: upload.offset,
                        lambda: self.told.total,
                        lambda: frames.HASHING if have and upload.offset == have else frames.DATA,
                    ),
                )
                if who != "data":
                    return False, None
                result = {"id": "0", "status": "saved"}
        except Declined as e:
            return False, e.reason
        except ItemFailed as e:
            result = {"id": "0", "status": "failed", "reason": e.reason}
        except (OSError, iroh.IrohError):
            return False, None
        await self._tell(offer, {"0": result})
        return result["status"] == "saved", None

    async def _offer(self, offer) -> str | None:
        """Receives what `offer` holds. Returns why it is declined, or None when it is over."""
        peer = self.peer
        if "x-peerdrop-hold" in offer:
            return "unauthorized"
        # Once more for one that came in pages: the token may have gone or run out meanwhile.
        token, record, reason = await self._refused(offer)
        if reason:
            return reason
        if "manifest" not in offer and contradicts_itself(offer["items"]):
            return "manifest_invalid"
        if over_a_cap(offer["items"], self.limits):
            return "too_large"
        into = Path(record["target"]) if record else self.into or peer.inbox
        if not self._may_be_granted(token):  # the inbox may itself be a missing grant folder
            into.mkdir(parents=True, exist_ok=True)
        root = into.resolve()
        take = [
            i
            for i in offer["items"]
            if acceptable(i, self.limits) and not (os.name == "nt" and rules.too_long(str(root), i["path"]))
        ]
        take = self._metadata(take, record)
        if not take:
            return "unsupported"
        delivery = offer.get("delivery_id", offer["transfer_id"])
        if not token and "manifest" not in offer and self._known_without_token(offer, delivery):
            peer.let_in(self.conn)
        # Nobody is asked about files that have no way to come (§5.2).
        routes = self.negotiated.routes
        if not await route.reached(self.conn, route.CONTROL_PATH, routes.payload_on):
            return "route_policy"
        # One attempt at a delivery runs at a time (§9.4).
        lock = peer._lock(self.from_id, delivery)
        try:
            async with asyncio.timeout(TURN):
                await lock.acquire()
        except (TimeoutError, Declined):
            return "busy"
        try:
            await peer._reconcile(self.from_id, delivery)
            with peer._use(token, record, self.from_id, delivery, take) as spend:
                return await self._answer(offer, take, root, token, delivery, spend)
        except Declined as e:
            return e.reason
        finally:
            try:
                await peer._reconcile(self.from_id, delivery)
            finally:
                lock.release()

    def _metadata(self, take, record) -> list[dict]:
        """What §11.4 and §11.10 let through: only what is negotiated, so a person turned it on, and what
        the token names, if one was proved. A link without that is skipped; a file goes without
        its execute bit, and a text without its hint."""

        def may(name):
            granted = record is None or name in record.get("experiments", ())
            return self.negotiated.has(name) and granted

        links, runs = may(capability.X_SYMLINK), may(capability.X_EXEC_MODE)
        take = [i for i in take if links or i["kind"] != "x-symlink"]
        no = {n for n, ok in (("x-exec", runs), ("x-text-intent", may(capability.X_TEXT_INTENT))) if not ok}
        return [{k: v for k, v in i.items() if k not in no} for i in take]

    async def _check_proof(self, message) -> tuple:
        """The id and the record of the token that this `offer` or `fetch` proves (§8.3). From then on
        its holder makes no room for strangers (§9.1), unless the token is spent."""
        auth, peer = message["auth"], self.peer
        if not self.negotiated.has("token"):
            raise Declined("token_invalid")  # never read as a request without it (§4.3)
        # shortcut: the store goes by the v1 id, so this reads every token.
        records = [lines[0] for lines in peer.store.all("tokens") if lines and "token" in lines[0]]
        known = {proofs.token_id(rules.token_secret(r["token"])): r for r in records}
        record = known.get(auth["token_id"])
        if not record:
            raise Declined("token_invalid")
        secret, challenge = rules.token_secret(record["token"]), self.negotiated.ours["challenge"]
        of = not self.initiator, await self.control.number(), message
        mac = proofs.of_message(secret, challenge, peer.id, self.from_id, *of)
        if not rules.same_mac(mac, auth["mac"]):
            raise Declined("token_invalid")
        holder, key = record.get("peer"), rules.token_id(secret)
        if not record.get("first_peer"):
            peer._admit(record, message["type"], theirs=holder in (None, self.from_id))
        else:
            with peer.store.lock.where_supported():  # of two first peers one wins, in all processes
                lines = peer.store.read("tokens", key)
                if not lines:
                    raise Declined("token_invalid")
                holder = next((line["holder"] for line in lines[1:] if "holder" in line), None)
                peer._admit(record, message["type"], theirs=holder in (None, self.from_id))
                if holder is None:
                    peer.store.append("tokens", key, {"holder": self.from_id})
        delivery = message.get("delivery_id") or (message["transfer_id"] if message["type"] == "offer" else None)
        if peer._still_good(key, record, self.from_id, delivery):
            peer.let_in(self.conn)
        return key, record

    def _note_answer(self, offer, delivery, yes):
        """What the person says to one file counts for its copies at holders too (§11.11)."""
        if self.into or not self.peer.holding or len(offer["items"]) != 1:
            return
        item = offer["items"][0]
        if item["kind"] == "file" and "size" in item:
            self.peer.holds.note_answer(self.from_id, delivery, rules.item_digest(item), yes)

    async def _answer(self, offer, take, root, token, delivery, spend) -> str | None:
        """Answers an offer whose turn has come. `spend` spends a use of `token`."""
        peer = self.peer
        if token and not peer.store.read("tokens", token):
            return "token_invalid"  # gone while this waited for its turn
        # Without a token the folder is no part of the delivery (§9.4).
        place = shared.short_hash(str(root), True) if token else "fetch" if self.into else "none"
        marks = _marks(offer)
        known, before = peer._remembered(self.from_id, delivery)
        snapshot = offer.get("manifest", {}).get("snapshot_blake3")
        if known and not peer._same_delivery(known, place, marks, snapshot):
            return "delivery_conflict"
        here = what_is_here(offer["items"], known, before)
        if not here:
            return "delivery_conflict"
        settled, prove = here
        if known or token:
            peer.let_in(self.conn)
        wanted = take
        take = [i for i in take if i["id"] not in settled and i["id"] not in prove]
        stop = peer._stop(token)
        answering = Answering(offer, root, delivery, settled, prove, spend, stop, token)
        if not take:  # nobody is asked about a proof: it brings nothing
            if not prove:
                await self._tell(offer, settled)
                return None
            return await self._receive(answering, [], None)
        first = None if known else (place, marks, snapshot)
        shown = offer
        if self._may_be_granted(token):
            who, grant = await self._granted(offer, delivery, wanted, known)
            if who == "cancelled":
                return None  # dropped, and not answered (§6.7, rule 4)
            if isinstance(grant, Running):
                running, covered = grant, replace(answering, root=grant.folder.root, grant=grant)
                try:
                    peer._retry(self.from_id, delivery, known, grant=True)
                    reason = await self._receive(covered, take, first)
                    if reason != "storage_full":
                        return reason
                    grant = "free_space"
                except NotCovered as e:
                    grant = e.why
                finally:
                    running.release()
            if reason := shared.Ways(peer, token, self.paired).ended():
                return reason
            if grant:
                shown = {**offer, "not_covered": grant}  # for the person here, never for the sender
        if self.previews_of and self.negotiated.has(capability.X_PREVIEW):
            try:
                seen = await preview.ask(self.control, offer["transfer_id"], self.previews_of(take))
            except preview.Cancelled:
                return None  # dropped, and not answered (§6.7, rule 4)
            shown = {**shown, "previews": seen}
        with peer._places.prompt(not (token or self.number or self.paired or self.into or known)):
            who, answer = await race(
                cancelled=self._cancelled(offer),
                unpaired=peer.trust.unpaired(self.paired),
                answer=self.ask(shown) if self.ask else asyncio.sleep(0, True),
                never=self._refuse_streams(),
                stopped=stop.wait(),
                late=asyncio.sleep(frames.ANSWER),
            )
        if who == "cancelled":
            return None  # dropped, and not answered (§6.7, rule 4)
        if who == "late":
            return "no_answer"
        if reason := shared.Ways(peer, token, self.paired).ended():
            return reason  # also when a yes came in the same moment
        if stop.is_set():
            return "user_declined"
        if answer is not True:
            selected = set(answer or ())
            take = [i for i in take if i["id"] in selected]
        if not take:
            with suppress(OSError):  # then a copy at a holder is a question again
                self._note_answer(offer, delivery, False)
            return "user_declined"
        self._note_answer(offer, delivery, True)
        peer.let_in(self.conn)
        if not root.exists():
            root.mkdir(parents=True, exist_ok=True)
        peer._retry(self.from_id, delivery, known)
        return await self._receive(answering, take, first)

    def _may_be_granted(self, token) -> bool:
        """Whether a receive grant is looked at: only for what a paired peer offers by itself (G2)."""
        on = self.peer.receive_grants and self.paired
        return bool(on and not (token or self.number or self.into))

    def _ranges(self, item) -> bool:
        return self.negotiated.has("bao_ranges") and Fetch.can_take(item)

    async def _granted(self, offer, delivery, wanted, known) -> tuple:
        """What ended this: "cancelled" by the sender, or else with the answer of `Grants.take`."""
        peer = self.peer
        # Of every item, also one that was saved before (G3).
        needed = sum(i.get("size", 0) for i in wanted)
        needed += sum(bao.outboard_len(i["size"]) for i in wanted if self._ranges(i))

        def decide():
            by = known.get("by", "person") if known else "nobody"
            whole = len(wanted) == len(offer["items"])
            every = not known or len(known["items"]) == len(offer["items"])
            local = route.local_now(self.conn)
            asked = Asked(delivery, wanted, needed, whole, every, by, local, peer.free, peer._process_writes)
            return peer.trust.grants.take(self.from_id, asked)

        if (grant := decide()) != "not_local":
            return "decided", grant
        who, near = await race(
            cancelled=self._cancelled(offer),
            unpaired=peer.trust.unpaired(self.paired),
            near=route.reached(self.conn, shared.LOCAL_PATH, route.is_local),
            never=self._refuse_streams(),
            stopped=peer.cancelled.wait(),
        )
        return who, decide() if who == "near" and near else grant

    async def _cancelled(self, offer):
        """Returns once the sender cancels the open offer."""
        while True:
            message = await self.control.hear()
            if message.get("transfer_id") != offer["transfer_id"]:
                raise Malformed("another transfer")
            if message["type"] == "cancel" and "item_ids" not in message:
                return
            if message["type"] != "progress":
                raise Malformed("not expected before the answer")

    async def _word(self, offer) -> Stop:
        """What the sender stops next."""
        while True:
            message = await self.control.hear()
            if message["type"] != "progress":
                return heard(message, offer["transfer_id"], self.offered)
            if message["transfer_id"] != offer["transfer_id"]:
                raise Malformed("another transfer")
            self.told.hear(message)  # only advice

    async def _refuse_streams(self):
        while True:
            header, stream = await self.streams.next()
            if header.mode == 2 and not self.negotiated.has(capability.X_SMALL_BATCH):
                raise Malformed("a batch stream without x-small-batch")
            if header.zstd and not self.negotiated.has(capability.X_COMPRESS_ZSTD):
                raise Malformed("a packed stream without x-compress-zstd")
            await stop(stream)

    async def _receive(self, answering, take, first) -> str | None:
        """Takes the items of `take`. `first`: what to remember of a delivery that is new."""
        a = answering
        offer, root, delivery, settled, prove = a.offer, a.root, a.delivery, a.settled, a.prove
        spend, over, grant = a.spend, a.over, a.grant
        place = grant.folder.path if grant else None
        peer, transfer = self.peer, offer["transfer_id"]
        if first and peer._remembered(self.from_id, delivery)[0]:
            return "busy"  # another process took it while the person thought: its parts stay as they are
        self.offered = {i["id"] for i in offer["items"]}
        wishes, seen, can_pause = self.wishes or peer._wishes(), 0, self.control.has("pause")
        stops, board = self.stops, Board(transfer)
        files = {i["id"]: i for i in take if i["kind"] == "file"}
        total = sum(i.get("size", 0) for i in files.values())
        limit = 2**64 - 1 if peer.max_bytes is None else peer.max_bytes
        if total > limit:
            return "too_large"
        if files:
            peer._prune_partials(root)
        partials = {id: peer._partial(root, self.from_id, delivery, i) for id, i in files.items()}
        starts, parts, fetches = {}, {}, {}
        held = {id: i.get("size", 0) for id, i in files.items()}  # what each file still needs
        for id, item in files.items():
            if self._ranges(item):
                fetches[id] = fetch = Fetch(item, partials[id])
                await asyncio.to_thread(fetch.look, not first)
                held[id] += fetch.outboard_len - fetch.here
                continue
            have = partials[id].stat().st_size if partials[id].exists() else 0
            # A part is not used once its delivery is forgotten (§7.2).
            if not first and 0 < have <= item.get("size", 0):
                parts[id] = have
                held[id] -= shared.on_disk(partials[id])
        if not peer._fits(root, held):
            return "storage_full"
        for id, have in parts.items():
            starts[id] = have, await self._hash(board, id, partials[id], have)
        if not peer._fits(root, held):  # that may have taken a while
            return "storage_full"
        results, all_there = {}, asyncio.Event()
        unsettled = files.keys() | prove.keys()
        forgotten = False

        def settle(id, status, reason=None, digest=None, dropped=False):
            nonlocal forgotten
            results[id] = {"id": id, "status": status} | ({"reason": reason} if reason else {})
            board.ended(id)
            held.pop(id, None)
            if id not in prove:
                line = results[id] | ({"blake3": digest} if digest else {})
                line |= {"dropped": True} if dropped else {}
                try:
                    peer.store.append("deliveries", [self.from_id, delivery], line)
                except OSError:  # what can't be remembered is not told either (§9.3)
                    forgotten = True
                    all_there.set()
            self.moved += 1
            unsettled.discard(id)
            if not unsettled:
                all_there.set()

        names = rules.without_clashes([i["path"] for i in take])
        names = {i["id"]: name for i, name in zip(take, names)}
        inc = shared.Incoming(
            transfer, root, files, partials, starts, names, held, limit - total, settle,
            [self.from_id, delivery], a.token, place,
        )  # fmt: skip
        # The files that still wait for their stream, and the work on the others.
        proofs = {i["id"]: i for i in offer["items"] if i["id"] in prove}
        waiting = {id: i for id, i in (files | proofs).items() if id not in fetches}
        stopped_batch: dict[str, int] = {}
        in_batch: set[str] = set()
        jobs = {}
        # The sender hashes what is there of these first, and tells how far it is.
        hashes = {id: have for id, (have, _) in starts.items()}
        hashes |= {id: i["size"] for id, i in proofs.items()}
        self.told = Told(hashes)

        async def cancel_when_over():
            await over.wait()
            wishes.add(Stop("cancel"))

        async def end_jobs(ids):
            ended = [job for id in ids for job in jobs.get(id, ())]
            for job in ended:
                job.cancel()
            await asyncio.gather(*ended, return_exceptions=True)

        async def halt(stop):
            """Stops the items that `stop` names. One that was given its name stays."""
            for id in stop.ids & fetches.keys():
                fetches[id].halt()
            await end_jobs(stop.ids)
            for id in stop.ids & (files.keys() | prove.keys()):
                item = waiting.pop(id, None)
                if item is not None and id not in starts and id not in prove and batch.eligible(item):
                    stopped_batch[id] = item["size"]
                if id in in_batch:
                    continue
                if results.get(id, {}).get("status") not in (None, "paused"):
                    continue
                if stop.halt == "pause":
                    settle(id, "paused")
                    continue
                if id in partials:
                    partials[id].unlink(missing_ok=True)
                    outboard_of(partials[id]).unlink(missing_ok=True)
                settle(id, "cancelled", dropped=True)

        def patience():
            # A sender that never told how far it is has longer (§3.4).
            mute = not self.told.total and not hashes.keys().isdisjoint(waiting)
            return frames.HASHING if mute else frames.DATA

        async def say_last(stop, before):
            """Says `stop` behind what is on its way out. False if the peer does not read it."""
            with suppress(TimeoutError):
                async with asyncio.timeout(frames.LAST_WORD):
                    if (not before or await before) and not self.control.writing:
                        await self.control.say_stop(transfer, stop)
                        return True
            return False

        key, who, tasks, accepted, lost = object(), "done", [], False, None
        # What goes out on stream 0. Nothing here waits for it: a peer that does not read must not hold up a stop.
        telling, unsaid = None, None
        if grant:  # before its bytes are held, as the check counts them itself
            if why := grant.grants.again(grant, route.local_now(self.conn)):
                raise NotCovered(why)
            grant.counted = True  # nothing waits from here to `accept`
        if first:  # on disk before `accept` leaves, so that a retry matches after a crash
            peer._remember(self.from_id, delivery, *first, by="grant" if grant else "person")
        if files:  # a proof alone may have no inbox
            peer._room_held[key] = root.stat().st_dev, held
        try:
            if grant:
                self._note_answer(offer, delivery, True)
                grant.sent = True  # not before the record: if that fails, the use is given back
            spend(i["id"] for i in take)
            accepted = True
            wants = [{"id": i["id"]} for i in take]
            for want in wants:
                if want["id"] in starts:
                    have, hasher = starts[want["id"]]
                    want |= {"offset": have, "prefix_blake3": hasher.hexdigest()}
                elif want["id"] in fetches:
                    want["ranges"] = fetches[want["id"]].first()
            wants += [{"id": id, "offset": i["size"], "prefix_blake3": prove[id]} for id, i in proofs.items()]
            if prove:
                turn = {i["id"]: n for n, i in enumerate(offer["items"])}
                wants.sort(key=lambda want: turn[want["id"]])
            await self._say_all({"type": "accept", "transfer_id": transfer}, wants, offer)
            if grant:
                peer.report({
                    "event": "accepted_by_grant", "from": self.from_id, "into": str(place),
                    "delivery_id": delivery, "grant": grant.grant["id"], "items": offer["items"],
                })  # fmt: skip
            for fetch in fetches.values():
                await self._ask_ranges(inc, fetch)
            # `accept` may have waited for room until long after this was over.
            if over.is_set() or not peer.trust.stands(self.paired):
                unsaid = Stop("cancel")
                stops.add(unsaid)
            for item in take:
                if stops.halt():
                    break
                if item["kind"] == "dir":
                    settle(item["id"], *peer._save_inline(root, item, names[item["id"]]))
                elif item["kind"] == "x-symlink":
                    settle(item["id"], *peer._save_link(root, item, names[item["id"]]))
            if (files or prove) and not stops.halt():
                # shortcut: one clock for all files; give each its own if one that stalls beside
                # others keeps anyone waiting.
                payload_on = self.negotiated.routes.payload_on
                local = grant and grant.grant["routes"] == "local"
                works = {
                    "no_route": route.lost(
                        self.conn,
                        (lambda path: route.is_local(path) and payload_on(path)) if local else payload_on,
                        (self.negotiated.routes, wishes) if can_pause else None,
                    ),
                    "never": self._take_streams(inc, waiting, prove, fetches, jobs, board, stopped_batch, in_batch),
                    "silent": stalled(lambda: (self.moved, board.changes), lambda: self.told.total, patience),
                }
                works = {name: asyncio.create_task(work) for name, work in works.items()}
                tasks += [
                    *works.values(),
                    asyncio.create_task(cancel_when_over()),
                    asyncio.create_task(peer._cancel_unpaired(self.paired, wishes)),
                ]
                if grant:
                    tasks.append(asyncio.create_task(peer._cancel_ungranted(grant, wishes)))
            while (files or prove) and not stops.halt():
                who, stop = await race(
                    done=all_there.wait(),
                    word=self._word(offer),
                    wish=wishes.after(seen),
                    **{name: asyncio.shield(work) for name, work in works.items()},
                    look=asyncio.sleep(EVERY),
                )
                if who == "look":
                    if telling and not telling.done():
                        continue
                    if not telling or telling.result():
                        telling = asyncio.create_task(self.control.advise(board))
                        continue
                    who = "silent"
                if who == "wish":
                    stop = wishes.all[seen].within(self.offered)
                    seen += 1
                    if not stop:
                        continue
                if who not in ("word", "wish"):
                    break
                stops.add(stop)
                says = who == "wish" and (can_pause or stop == Stop("cancel"))
                if stop.ids is None:
                    unsaid = stop if says else None  # said once nothing is written any more
                    break
                await halt(stop)
                if says:
                    telling = asyncio.create_task(say_last(stop, telling))
            # Also one that is over: only its result tells that it broke the protocol.
            if who == "done" and (batches := jobs.get(None)):
                done_batches, _ = await asyncio.wait(batches, timeout=0.5)
                for task in done_batches:
                    task.result()
            if who == "no_route":
                raise Lost  # what arrived stays (§5.2, step 3)
        except Exception as e:
            if not accepted:
                raise
            lost = e
        except asyncio.CancelledError:
            if telling:
                telling.cancel()
            raise
        finally:
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
            await end_jobs(list(jobs))
            peer._room_held.pop(key, None)
            for id, partial in partials.items():
                # What is left of a pipe can't be used again.
                if "size" not in files[id] or stops.halt_of(id) == "cancel":
                    partial.unlink(missing_ok=True)
                if not partial.exists():
                    outboard_of(partial).unlink(missing_ok=True)
            if files:
                with suppress(OSError):  # others are in there, or it is gone
                    (root / rules.PARTIALS).rmdir()
        try:
            if telling and lost:
                telling.cancel()
            elif unsaid and not await say_last(unsaid, telling) or telling and not await telling:
                lost = Lost()  # no word fits behind half of one
        except Lost as e:
            lost = e
        # Also after a lost connection, so that the sender can ask how each item ended (§9.5).
        taken = {i["id"] for i in take}
        for id in self.offered - settled.keys() - prove.keys() - taken:
            settle(id, "skipped")
        for id in taken | prove.keys():
            # A cancel wins over a pause (§6.7, rule 1), and a cancel by name is final (§6.7, rule 8).
            paused = results.get(id, {}).get("status") == "paused"
            if id not in results or paused and stops.halt_of(id) == "cancel":
                if stops.halt_by_name(id) == "cancel":
                    settle(id, "cancelled", dropped=True)
                else:
                    end = {"cancel": ["cancelled"], "pause": ["paused"]}
                    settle(id, *end.get(stops.halt_of(id), ["failed", "not_received"]))
        if lost:
            raise lost
        if forgotten:
            raise Lost  # even the last result must be stored before sending complete
        if who == "wish" and stops.halt() == "pause" and not can_pause:
            raise Lost  # the sender only sees that the connection ends (§4.3)
        event = None
        if take:
            event = {
                "event": "received", "from": self.from_id, "into": str(place or root),
                "delivery_id": delivery, 
                "resumed": {id: have for id, (have, _) in starts.items()}
                | {id: f.here for id, f in fetches.items()},
            }  # fmt: skip
        await self._tell(offer, settled | results, event)
        return None

    async def _say_all(self, message, entries, offer):
        delivery = offer.get("delivery_id", offer["transfer_id"])
        snapshot = offer.get("manifest", {}).get("snapshot_blake3")
        for page in answer(message, entries, delivery, snapshot, self.limits):
            await self.control.say(page)

    async def _tell(self, offer, results, event=None):
        """Sends the results. If the session has only this transfer, stays until the sender ends the
        connection."""
        skipped = {i["id"]: {"id": i["id"], "status": "skipped"} for i in offer["items"]}
        items = self.results = list((skipped | results).values())
        transfer = offer["transfer_id"]
        await self._say_all({"type": "complete", "transfer_id": transfer}, items, offer)
        if event:
            self.peer.report(event | {"items": items})
        if self.negotiated.has("multi_transfer"):
            return
        with suppress(TimeoutError, Lost):  # until the sender ends the connection
            async with asyncio.timeout(frames.LAST_WORD):
                while True:
                    await self._word(offer)  # too late to change a result

    async def _hash(self, board, id, file, length):
        """Hashes what is there of a file, while the sender hears how far that is."""

        def hashed(n):
            board.hashed(id, length, n)

        work = asyncio.create_task(asyncio.to_thread(shared.hash_start, file, length, hashed))
        while not (await asyncio.wait({work}, timeout=EVERY))[0]:
            await self.control.advise(board)  # where it can't be said, `accept` fails next
        board.ended(id)
        return work.result()

    async def _take_streams(self, inc, waiting, prove, fetches, jobs, board, stopped_batch, in_batch):
        """Hands each stream to the file it fits, and stops the others (§7.1)."""
        broken = asyncio.get_running_loop().create_future()

        async def run_batch(stream):
            try:
                await self._take_batch(inc, waiting, prove, fetches, stream, board, stopped_batch, in_batch)
            except Malformed as e:
                if self.negotiated.has("multi_transfer"):
                    self.conn.close(frames.PROTOCOL_ERROR, b"protocol error")
                if not broken.done():
                    broken.set_exception(e)
                raise

        while True:
            who, value = await race(next=self.streams.next(), broken=asyncio.shield(broken))
            if who == "broken":
                return
            header, stream = value
            if header.zstd and not self.negotiated.has(capability.X_COMPRESS_ZSTD):
                raise Malformed("a packed stream without x-compress-zstd")
            if header.mode == 2:
                if not self.negotiated.has(capability.X_SMALL_BATCH):
                    raise Malformed("a batch stream without x-small-batch")
                if header.transfer != inc.transfer:
                    await stop(stream)
                    continue
                self.moved += 1
                jobs.setdefault(None, []).append(asyncio.create_task(run_batch(stream)))
                continue
            if header.transfer == inc.transfer and header.mode == 1:
                fetch = fetches.get(header.item)
                range_ = fetch and fetch.arrived(header)
                if not range_:
                    await stop(stream)
                    continue
                self.moved += 1
                work = self._take_range(inc, fetch, range_, stream)
                jobs.setdefault(header.item, []).append(asyncio.create_task(work))
                continue
            ours = header.transfer == inc.transfer and header.mode == 0
            # Taken out: a second stream for a file finds nothing.
            item = waiting.pop(header.item, None) if ours else None
            if not item:
                await stop(stream)
                continue
            self.moved += 1
            self.told.forget(item["id"])
            if digest := prove.get(item["id"]):
                work = self._prove(inc, item, digest, header, stream)
            else:
                work = self._take(inc, item, header, stream, board)
            jobs[item["id"]] = [asyncio.create_task(work)]

    async def _take_batch(self, inc, waiting, prove, fetches, stream, board, stopped_batch, in_batch):
        """Takes one mode 2 small-file batch stream (§11.9)."""

        class _ItemStopped(Exception):
            pass

        def claim(item_id: str, file_len: int) -> dict | None:
            if item_id in waiting:
                item = waiting[item_id]
                ok = (
                    batch.eligible(item)
                    and item_id not in inc.starts
                    and item_id not in prove
                    and file_len == item["size"]
                )
                waiting.pop(item_id)
                if not ok:
                    inc.settle(item_id, "failed", "not_received")
                    return None
                self.told.forget(item_id)
                in_batch.add(item_id)
                return item
            if item_id in stopped_batch:
                expected_size = stopped_batch.pop(item_id)
                if file_len == expected_size:
                    return {"_drain_id": item_id}
                return None
            if item_id in fetches and not fetches[item_id].over:
                fetches[item_id].halt()
                fetches[item_id].over = True
                inc.settle(item_id, "failed", "not_received")
            return None

        async def take(item: dict, file_len: int) -> bool:
            remaining = file_len + 32

            async def read_rec(n: int) -> bytes:
                nonlocal remaining
                data = await stream.read(n)
                remaining -= len(data)
                return data

            async def drain_rest() -> bool:
                try:
                    ok = await batch.drain_bytes(read_rec, remaining)
                except iroh.IrohError:
                    return False
                if ok:
                    self.moved += 1
                return ok

            if "_drain_id" in item:
                return await drain_rest()

            id = item["id"]
            partial = inc.partials[id]

            def settle_stopped():
                if self.stops.halt() is not None:
                    return
                halt_kind = self.stops.halt_by_name(id)
                if halt_kind == "pause":
                    inc.settle(id, "paused")
                elif halt_kind == "cancel":
                    inc.settle(id, "cancelled", dropped=True)

            try:
                if self.stops.halt_of(id):
                    raise _ItemStopped
                shared.partials_in(inc.root)
                inc.held[id] = file_len
                with open(partial, "wb", buffering=0) as f:
                    save = self.peer._writer(f, inc, item)

                    def write(data: bytes):
                        if self.stops.halt_of(id):
                            raise _ItemStopped
                        save(data)
                        self.moved += 1
                        board.moved(id, f.tell())

                    computed, trailer = await batch.read_record_body(read_rec, file_len, write)
                    if computed != trailer or item.get("blake3") not in (None, trailer.hex()):
                        raise ItemFailed("hash_mismatch")
                    await asyncio.to_thread(os.fsync, f.fileno())
                    if self.stops.halt_of(id):
                        raise _ItemStopped
                    rules.may_run(f.fileno(), item)
                digest = computed.hex()
                self.peer._move(partial, inc.root, inc.names[id], self.peer._intend(inc, id, digest))
                inc.settle(id, "saved", digest=digest)
                return True
            except asyncio.CancelledError:
                with suppress(OSError):
                    partial.unlink(missing_ok=True)
                raise
            except _ItemStopped:
                with suppress(OSError):
                    partial.unlink(missing_ok=True)
                if self.stops.halt() is not None:
                    return False
                drained = await drain_rest()
                settle_stopped()
                return drained
            except ItemFailed as e:
                with suppress(OSError):
                    partial.unlink(missing_ok=True)
                inc.settle(id, "failed", e.reason)
                return await drain_rest()
            except (EOFError, iroh.IrohError):
                with suppress(OSError):
                    partial.unlink(missing_ok=True)
                if self.stops.halt_by_name(id):
                    settle_stopped()
                elif self.conn.close_reason() is None:
                    inc.settle(id, "failed", "not_received")
                return False
            except OSError as e:
                with suppress(OSError):
                    partial.unlink(missing_ok=True)
                reason = "storage_full" if e.errno == errno.ENOSPC else "not_saved"
                inc.settle(id, "failed", reason)
                return await drain_rest()
            finally:
                in_batch.discard(id)

        try:
            await batch.read_batch(stream.read, claim, take)
        except iroh.IrohError:
            pass
        finally:
            await stop(stream)

    async def _ask_ranges(self, inc, fetch):
        if ranges := fetch.more():
            id = fetch.item["id"]
            request = {"type": "range_request", "transfer_id": inc.transfer, "item_id": id}
            await self.control.say(request | {"ranges": ranges})

    async def _take_range(self, inc, fetch, range_, stream):
        """Takes one range. With the last one the file is whole."""
        id = fetch.item["id"]

        def wrote(length):
            self.moved += 1
            inc.held[id] = max(0, inc.held.get(id, 0) - length)

        try:
            shared.partials_in(inc.root)
            try:
                torn = await fetch.take(range_, stream.read, wrote)
            finally:
                await stop(stream)
            if fetch.over or self.conn.close_reason() is not None:
                return  # `_receive` learns of a lost connection too
            if torn:
                fetch.again(*torn)
            await self._ask_ranges(inc, fetch)
            if not fetch.whole():
                return
            # A range that ends beside this one leaves the file alone: Windows renames none that is open.
            fetch.saving = True
            await shared.to_disk(fetch.sync, fetch.partial, fetch.outboard_file)
            if fetch.over:
                return  # stopped meanwhile
            # Nothing from here on waits, so a cancel cannot come in between.
            intend = self.peer._intend(inc, id, fetch.item["blake3"])
            self.peer._move(fetch.partial, inc.root, inc.names[id], intend)
            fetch.over = True
            inc.settle(id, "saved", digest=fetch.item["blake3"])
        except ItemFailed as e:
            reason = e.reason
        except OSError as e:
            reason = "storage_full" if e.errno == errno.ENOSPC else "not_saved"
            if fetch.saving:  # also a sync on the way to its name
                shared.remove_partials(fetch.partial, fetch.outboard_file)
        else:
            return
        # What was checked stays for the next attempt, unless the disk refused to save it.
        if not fetch.over:
            fetch.over = True
            inc.settle(id, "failed", reason)

    async def _prove(self, inc, item, digest, header, stream):
        """Whether the sender's file still has `digest`, from a stream with only that or with the
        whole file. Nothing is written."""
        status = ["failed", "not_received"]
        hasher, length = blake3(), header.body_len

        def write(data):
            self.moved += 1

        try:
            if header.offset and (header.offset, length) == (item["size"], 0):
                told = await rules.read_exact(stream.read, 32)
                if await stream.read(1):
                    raise ItemFailed("not_received")
                told = told.hex()
            elif header.offset or length is None:
                raise ItemFailed("not_received")
            else:
                await rules.read_file_body(stream.read, length, item, 0, hasher, write, unpacks(header))
                told = hasher.hexdigest()
            status = ["saved"] if told == digest else ["failed", "hash_mismatch"]
        except ItemFailed as e:
            status = ["failed", e.reason]
        except (EOFError, iroh.IrohError):
            pass
        finally:
            await stop(stream)
        inc.settle(item["id"], *status)

    async def _take(self, inc, item, header, stream, board):
        """Takes one whole file, or the rest of it."""
        id, reason = item["id"], None
        partial = inc.partials[id]
        try:
            offset = header.offset
            start, hasher = inc.starts.get(id, (0, None)) if offset else (0, blake3())
            # The rest that was asked for, or the whole file (§7.3).
            if offset != start or (header.body_len is None) != ("size" not in item):
                raise ItemFailed("not_received")
            shared.partials_in(inc.root)
            if not offset:  # the old part goes, if there was one
                inc.held[id] = item.get("size", 0)
            counting = self.peer._counting(None if "size" in item else inc.token, *inc.delivery, id)
            with counting as count, open(partial, "r+b" if offset else "wb", buffering=0) as f:
                f.seek(offset)
                save = self.peer._writer(f, inc, item)

                def write(data):
                    count(len(data))
                    save(data)
                    self.moved += 1
                    board.moved(id, f.tell())

                length = UNKNOWN_LENGTH if header.body_len is None else header.body_len
                await rules.read_file_body(stream.read, length, item, offset, hasher, write, unpacks(header))
                await shared.to_disk(lambda: os.fsync(f.fileno()), partial)
                rules.may_run(f.fileno(), item)
            # Nothing from here to the return waits, so a cancel cannot come in between.
            digest = hasher.hexdigest()
            self.peer._move(partial, inc.root, inc.names[id], self.peer._intend(inc, id, digest))
            return inc.settle(id, "saved", digest=digest)
        except ItemFailed as e:
            reason = e.reason
        except iroh.IrohError:
            if self.conn.close_reason() is not None:
                return None  # `_receive` learns it too, and keeps the file
            reason = "not_received"
        except OSError as e:
            reason = "storage_full" if e.errno == errno.ENOSPC else "not_saved"
        finally:
            if reason is None:  # cancelled
                await stop(stream)
            if header.zstd:  # a few bytes of it can make most of the file (§11.6); once saved it is gone
                with suppress(OSError):
                    partial.unlink(missing_ok=True)
        await stop(stream)
        if reason == "not_received":
            # The reset of a stream can overtake the word that says why, which ends this work.
            await asyncio.sleep(CROSSING)
        # Where it stopped, the next attempt goes on.
        if reason != "not_received" or "size" not in item:
            with suppress(OSError):  # in use still; the end of the transfer tries again
                partial.unlink(missing_ok=True)
        return inc.settle(id, "failed", reason)
