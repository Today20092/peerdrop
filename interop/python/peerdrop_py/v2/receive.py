"""The side that was connected to: greets, and receives what is offered (§6.2, §7.3)."""

import asyncio
import errno
import os
from contextlib import suppress
from pathlib import Path

from blake3 import blake3
from iroh import iroh_ffi as iroh

from .. import peer as shared
from .. import rules
from ..rules import UNKNOWN_LENGTH, Declined, ItemFailed, Lost, Malformed
from . import frames, hello, route
from . import token as proofs
from .negotiated import Negotiated
from .offer import acceptable, contradicts_itself, over_a_cap
from .session import Control, Streams, race, refuse_others, stands_still, stop

OFFERS = 64  # the most of one connection; each one can cost a question


async def serve(peer, conn):
    """Serves one connection for `peer`, a `peerdrop_py.peer.Peer`."""
    async with asyncio.timeout(frames.FIRST_MESSAGE):
        control = Control(await conn.accept_bi())
    streams, others = Streams(conn), asyncio.create_task(refuse_others(conn))
    try:
        await Serving(peer, conn, control, streams).run()
        await control.finish()
        # The last message must arrive before the connection goes.
        with suppress(TimeoutError):
            async with asyncio.timeout(5):
                await conn.closed()
    except Malformed:
        conn.close(frames.PROTOCOL_ERROR, b"protocol error")
        raise
    finally:
        others.cancel()
        streams.drop()
        control.drop()


class Serving:
    def __init__(self, peer, conn, control, streams):
        self.peer, self.conn, self.control, self.streams = peer, conn, control, streams
        self.from_id = conn.remote_id().to_bytes().hex()
        self.moved = 0  # changes whenever something arrives

    async def run(self):
        first = await self.control.hear(frames.FIRST_MESSAGE)
        if first["type"] == "probe":
            # shortcut: shows itself to nobody over v2; answer with a profile once v2 peers find
            # each other on the local network.
            return await self.control.say({"type": "refused", "reason": "not_discoverable"})
        if first["type"] != "hello":
            raise Malformed("no hello")
        no_route = {"type": "decline", "reason": "route_policy"}
        if not route.honoured(first["route_policy"]):
            return await self.control.say(no_route)
        # Without labels, as a probe gets none either (§4.1).
        ours = hello.ours()
        self.negotiated = Negotiated(self.from_id, ours, first)
        routes = self.negotiated.routes
        if not await route.reached(self.conn, route.CONTROL_PATH, routes.control_on):
            return await self.control.say(no_route)
        await self.control.say(ours)
        self.limits = self.negotiated.limits
        self.control.limits = hello.frame_limits(self.limits)
        seen, last = set(), None
        while len(seen) < OFFERS:
            self.control.lists = True
            try:
                message = await self.control.hear(2 * frames.FIRST_MESSAGE)
            except Lost:
                return
            transfer = message.get("transfer_id")
            if message["type"] in ("cancel", "progress") and transfer == last:
                continue  # late word on the offer that was just declined (§6.2)
            if message["type"] != "offer" or transfer in seen:
                raise Malformed("not an offer, or an old one")
            if len(message["items"]) > self.limits["max_items_per_page"]:
                raise Malformed("more items than this peer takes")
            seen.add(transfer)
            self.control.lists = False
            reason = await self._offer(message)
            if not reason:
                return
            last = transfer
            self.peer.report({"event": "declined", "from": self.from_id, "reason": reason})
            await self.control.say({"type": "decline", "transfer_id": transfer, "reason": reason})

    async def _offer(self, offer) -> str | None:
        """Receives what `offer` holds. Returns why it is declined, or None when it is over."""
        peer, token, record = self.peer, None, None
        if "auth" in offer:
            try:
                token, record = self._prove(offer)
            except Declined as e:
                return e.reason
        elif not peer.inbox or not peer.ask:
            return "unauthorized"
        if contradicts_itself(offer["items"]):
            return "manifest_invalid"
        if over_a_cap(offer["items"], self.limits):
            return "too_large"
        # Nobody is asked about files that have no way to come (§5.2).
        routes = self.negotiated.routes
        if not await route.reached(self.conn, route.CONTROL_PATH, routes.payload_on):
            return "route_policy"
        into = Path(record["target"]) if record else peer.inbox
        into.mkdir(parents=True, exist_ok=True)
        root = into.resolve()
        take = [
            i for i in offer["items"]
            if acceptable(i, self.limits) and (root / i["path"]).resolve().is_relative_to(root)
        ]  # fmt: skip
        if not take:
            return "unsupported"
        # One attempt at a delivery runs at a time (§9.4).
        #
        # shortcut: without a token nothing else is kept of a delivery, so a retry saves a second
        # copy; remember the results once v2 has receipts.
        delivery = offer.get("delivery_id", offer["transfer_id"])
        lock = peer._lock(self.from_id, delivery)
        if lock.locked():
            return "busy"
        async with lock:
            try:
                with peer._use(token, record, self.from_id, delivery) as spend:
                    return await self._answer(offer, take, root, token, delivery, spend)
            except Declined as e:
                return e.reason

    def _prove(self, offer) -> tuple:
        """The id and the record of the token that `offer` proves (§8.3)."""
        auth, peer = offer["auth"], self.peer
        if not self.negotiated.has("token"):
            raise Declined("token_invalid")  # never read as an offer without it (§4.3)
        # shortcut: the store goes by the v1 id, so this reads every token.
        records = [lines[0] for lines in peer.store.all("tokens") if lines]
        known = {proofs.token_id(rules.token_secret(r["token"])): r for r in records}
        record = known.get(auth["token_id"])
        if not record:
            raise Declined("token_invalid")
        secret, challenge = rules.token_secret(record["token"]), self.negotiated.ours["challenge"]
        mac = proofs.of_offer(secret, challenge, peer.id, self.from_id, offer["transfer_id"])
        if not rules.same_mac(mac, auth["mac"]):
            raise Declined("token_invalid")
        peer._admit(record, "offer")
        return rules.token_id(secret), record

    async def _answer(self, offer, take, root, token, delivery, spend) -> str | None:
        peer, done, remember = self.peer, {}, lambda: None
        if token:
            # What keeps a use from paying for other files (§8.4, §9.4).
            place = shared.short_hash(str(root), True)
            items = {i["id"]: i for i in offer["items"]}
            known, marks, done = peer._carry_on(self.from_id, delivery, place, items)
            take = [i for i in take if i["id"] not in done]
            if not take:  # nobody is asked
                return await self._complete(offer, done, root)
            if not known:

                def remember():
                    peer._remember(self.from_id, delivery, place, marks)

        stop = peer._stop(token)
        who, answer = await race(
            cancelled=self._cancelled(offer),
            answer=peer.ask(offer) if peer.ask else asyncio.sleep(0, True),
            never=self._refuse_streams(),
            stopped=stop.wait(),
        )
        if who == "cancelled":
            return None  # dropped, and not answered (§6.7, rule 4)
        if who == "stopped" and token and not peer.store.read("tokens", token):
            return "token_invalid"  # revoked meanwhile
        if who == "stopped" or not answer:
            return "user_declined"
        if answer is not True:
            take = [i for i in take if i["id"] in answer]
            if not take:
                return "user_declined"

        def accepted():
            remember()
            spend()

        def note(result):
            if token:
                peer.store.append("deliveries", [self.from_id, delivery], result)

        return await self._receive(offer, take, root, done, stop, accepted, note)

    async def _cancelled(self, offer):
        """Returns once the sender cancels."""
        while True:
            message = await self.control.hear()
            if message.get("transfer_id") != offer["transfer_id"]:
                raise Malformed("another transfer")
            if message["type"] == "cancel":
                return
            if message["type"] != "progress":
                raise Malformed("not expected during a transfer")

    async def _refuse_streams(self):
        while True:
            _, stream = await self.streams.next()
            await stop(stream)

    async def _receive(self, offer, take, root, done, stop, accepted, note) -> str | None:
        """Takes the items of `take`. `done` holds how earlier ones ended. `accepted` runs before
        `accept` leaves, and `note` keeps each result."""
        peer, transfer = self.peer, offer["transfer_id"]
        files = {i["id"]: i for i in take if i["kind"] == "file"}
        total = sum(i.get("size", 0) for i in files.values())
        limit = 2**64 - 1 if peer.max_bytes is None else peer.max_bytes
        if total > limit:
            return "too_large"
        if files and total > peer._room(root):
            return "storage_full"
        results, all_there = {}, asyncio.Event()

        def settle(id, status, reason=None):
            results[id] = {"id": id, "status": status} | ({"reason": reason} if reason else {})
            note(results[id])
            self.moved += 1
            if files.keys() <= results.keys():
                all_there.set()

        partials = {id: peer._partial(root, self.from_id, transfer, id) for id in files}
        names = rules.without_clashes([i["path"] for i in take])
        names = {i["id"]: name for i, name in zip(take, names)}
        inc = shared.Incoming(
            transfer, root, files, partials, {}, names, [root.drive, total], limit - total, settle
        )
        jobs, key, who = set(), object(), "done"
        peer._room_held[key] = inc.held
        try:
            accepted()
            wants = [{"id": i["id"]} for i in take]
            await self.control.say({"type": "accept", "transfer_id": transfer, "items": wants})
            for item in take:
                if item["kind"] == "dir":
                    settle(item["id"], *peer._save_inline(root, item, names[item["id"]]))
            if files:
                who, _ = await race(
                    done=all_there.wait(),
                    cancelled=self._cancelled(offer),
                    stopped=stop.wait(),
                    never=self._take_streams(inc, jobs),
                    silent=stands_still(lambda: self.moved, frames.DATA),
                )
            if who == "stopped":
                cancel = {"type": "cancel", "transfer_id": transfer, "reason": "user_cancelled"}
                await self.control.say(cancel)
        finally:
            for job in jobs:
                job.cancel()
            await asyncio.gather(*jobs, return_exceptions=True)
            del peer._room_held[key]
            for partial in partials.values():
                partial.unlink(missing_ok=True)
            with suppress(OSError):  # others are in there, or it is gone
                (root / rules.PARTIALS).rmdir()
        for id in files.keys() - results.keys():
            cut = who in ("cancelled", "stopped")
            settle(id, *(["cancelled"] if cut else ["failed", "not_received"]))
        return await self._complete(offer, done | results, root)

    async def _complete(self, offer, results, root) -> None:
        """Tells the sender how every item ended, and stays until it has heard."""
        transfer = offer["transfer_id"]
        skipped = {i["id"]: {"id": i["id"], "status": "skipped"} for i in offer["items"]}
        items = list((skipped | results).values())
        await self.control.say({"type": "complete", "transfer_id": transfer, "items": items})
        self.peer.report({
            "event": "received", "from": self.from_id, "into": str(root), "items": items,
            "delivery_id": offer.get("delivery_id", transfer),
        })  # fmt: skip
        with suppress(TimeoutError, Lost):  # until the sender ends the connection
            async with asyncio.timeout(frames.LAST_WORD):
                while True:
                    await self._cancelled(offer)  # too late to change a result

    async def _take_streams(self, inc, jobs):
        """Hands each stream to the file it fits, and stops the others (§7.1)."""
        waiting = dict(inc.files)
        while True:
            header, stream = await self.streams.next()
            ours = header.transfer == inc.transfer and header.mode == 0
            # Taken out: a second stream for a file finds nothing.
            item = waiting.pop(header.item, None) if ours else None
            if not item:
                await stop(stream)
                continue
            self.moved += 1
            jobs.add(asyncio.create_task(self._take(inc, item, header, stream)))

    async def _take(self, inc, item, header, stream):
        """Takes one whole file."""
        id, reason = item["id"], None
        partial = inc.partials[id]
        try:
            # Only a whole file was asked for (§7.3).
            if header.offset or header.body_len != item.get("size"):
                raise ItemFailed("not_received")
            partial.parent.mkdir(exist_ok=True)
            with open(partial, "wb", buffering=0) as f:
                save = self.peer._writer(f, inc, item)

                def write(data):
                    save(data)
                    self.moved += 1

                length = UNKNOWN_LENGTH if header.body_len is None else header.body_len
                await rules.read_file_body(stream.read, length, item, 0, blake3(), write)
                await asyncio.to_thread(os.fsync, f.fileno())
            # Nothing from here to the return waits, so a cancel cannot come in between.
            self.peer._move(partial, inc.root, inc.names[id])
            return inc.settle(id, "saved")
        except ItemFailed as e:
            reason = e.reason
        except iroh.IrohError:
            reason = "not_received"
        except OSError as e:
            reason = "storage_full" if e.errno == errno.ENOSPC else "not_saved"
        finally:
            if reason is None:  # cancelled
                await stop(stream)
        await stop(stream)
        with suppress(OSError):  # in use still; the end of the transfer tries again
            partial.unlink(missing_ok=True)
        return inc.settle(id, "failed", reason)
