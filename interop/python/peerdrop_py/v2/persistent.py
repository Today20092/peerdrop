"""A connection that carries many transfers, from both sides (§4.2). Each has a control stream of
its own, so one that fails, stalls or stops leaves the others alone."""

import asyncio
import secrets
from contextlib import asynccontextmanager, suppress

from iroh import iroh_ffi as iroh

from ..rules import Lost, Malformed
from . import capability, frames, preview, room
from .session import Control, Ended, Streams, stop

FAREWELL = 5  # seconds that the other peer has to finish a stream that is over
REFUSED = 64  # the most operations of the other peer that came to nothing
OPERATIONS = 10_000  # the most that it may start: every id is remembered


async def connect(peer, link, about=None, takes=True) -> "Session":
    """Connects to the peer behind `link`, for any number of transfers from both sides. `takes`:
    whether that peer may start some too. It raises for a peer that can't, or that is not there."""
    from .. import peer as shared  # these need this module
    from . import capability, hello, route
    from . import link as links
    from .negotiated import greet

    reachable = await links.reachable(link, route.POLICIES[peer.route_policy])
    conn = await peer._connect(reachable, frames.ALPN)
    try:
        control = Control(await conn.open_bi())
        ours = hello.ours(shared.ABOUT if about is None else about, peer.route_policy, peer.compress, peer.small_batch)
        ours["capabilities"] += capability.metadata(peer.metadata)
        if peer.holding:
            ours["capabilities"].append(capability.X_PEERDROP_HOLD)
        negotiated = await greet(conn, control, ours)
        negotiated.require("multi_transfer")
    except BaseException as e:
        conn.close(frames.PROTOCOL_ERROR if isinstance(e, Malformed) else frames.DONE, b"")
        raise
    control.greeted(negotiated)
    session = Session(peer, conn, control, negotiated, True, takes=takes)
    session.start()
    return session


@asynccontextmanager
async def one_of(session):
    """`session`, started for one transfer alone."""
    session.start()
    try:
        yield session
    except asyncio.CancelledError:
        session.conn.close(frames.DONE, b"")
        raise
    finally:
        await session.end()


class Inbox:
    """The data streams of one transfer. `set_max_concurrent_uni_streams` bounds how many wait."""

    def __init__(self):
        self._arrived = asyncio.Queue()
        self.put = self._arrived.put_nowait
        self.next = self._arrived.get

    async def refuse(self):
        while not self._arrived.empty():
            await stop(self._arrived.get_nowait()[1])


class Session:
    """What every transfer of one connection shares, after both hellos. `push` and `fetch` start
    more from this side, also while others run; `takes` says whether the other side may.

    It lasts until `end`, or until the other peer ends it.
    """

    def __init__(self, peer, conn, control, negotiated, initiator, number=None, takes=True):
        self.peer, self.conn, self.negotiated, self.number = peer, conn, negotiated, number
        self.takes, self.initiator, self._control = takes, initiator, control
        self.previews = preview.Budget()  # over all its operations (§11.5)
        self._invited = number  # a code lets the other peer offer once (§11.2)
        self.most = negotiated.limits["max_concurrent_transfers"]
        self._slots = asyncio.Semaphore(self.most)  # what this side may still open
        self._used = set()  # the transfer_id of every operation so far, from either side
        self._inboxes = {}  # by transfer_id, where its data streams go
        self._reserved = {}  # marked offers require reserve on this session
        self._ready = {}  # or, by hold_id and pickup_id, the placement that got `ready` on it
        self._open = 0  # what the other side opened and is not over
        self._quiet = asyncio.Event()
        self._quiet.set()  # while none of these runs
        self._ending, self._theirs = asyncio.Event(), asyncio.Event()
        self._tasks = set()

    # --- What both sides do ---

    def start(self, first=None):
        """`first`: a control stream that came already."""
        self._run = asyncio.create_task(self.run(first))

    async def end(self):
        """Ends the session once every transfer is over. Nothing new starts on either side."""
        self._ending.set()
        with suppress(Malformed):
            await asyncio.shield(self._run)

    async def run(self, first=None):
        """Runs the session to its end."""
        works = [self._accept(first), self._data(), self._stream_0(), self._goodbye()]
        works = [asyncio.create_task(work) for work in works]
        code = frames.DONE
        try:
            done, _ = await asyncio.wait(works, return_when=asyncio.FIRST_COMPLETED)
            for work in done:
                work.result()
            if not self.initiator:
                with suppress(TimeoutError):
                    async with asyncio.timeout(frames.LAST_WORD):
                        await self.conn.closed()
        except Lost:
            pass  # it said all it had to, or is gone
        except Malformed:
            code = frames.PROTOCOL_ERROR
            raise
        finally:
            self._ending.set()
            self.conn.close(code, b"")
            # What runs ends with the connection.
            tasks = [*works, *self._tasks]
            for work in works:
                work.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
            self._control.drop()

    async def _goodbye(self):
        """Returns once both sides said that nothing more comes, and nothing runs."""
        await self._ending.wait()
        for _ in range(self.most):  # all of them: what this side started is over
            await self._slots.acquire()
        await self._control.finish()
        self._slots.release()  # who waits for one sees that it is over
        while True:
            await self._quiet.wait()
            with suppress(TimeoutError):
                async with asyncio.timeout(FAREWELL):
                    await self._theirs.wait()
            if self._quiet.is_set():
                return

    async def _stream_0(self):
        await self._control.ended()
        self._theirs.set()
        self._ending.set()
        await asyncio.Event().wait()

    def _spawn(self, work):
        task = asyncio.create_task(work)
        self._tasks.add(task)
        task.add_done_callback(self._tasks.discard)
        return task

    async def _accept(self, first):
        started = refused = 0
        while True:
            try:
                control, first = first or Control(await self.conn.accept_bi()), None
            except iroh.IrohError as e:
                raise Lost from e
            if self._open >= self.most:
                await control.refuse()
                continue
            started += 1
            if started >= OPERATIONS:
                self._ending.set()
            self._open += 1
            self._quiet.clear()

            def over(task):
                nonlocal refused
                refused += not (task.cancelled() or task.exception() is None and task.result())
                if refused >= REFUSED:
                    self._ending.set()

            self._spawn(self._serve(control)).add_done_callback(over)

    async def _data(self):
        """The one reader of data streams (§7.1): it hands each to its transfer."""
        streams = Streams(self.conn)
        try:
            while True:
                header, stream = await streams.next()
                if header.mode == 2 and not self.negotiated.has(capability.X_SMALL_BATCH):
                    raise Malformed("a batch stream without x-small-batch")
                if header.zstd and not self.negotiated.has(capability.X_COMPRESS_ZSTD):
                    raise Malformed("a packed stream without x-compress-zstd")
                if inbox := self._inboxes.get(header.transfer):
                    inbox.put((header, stream))
                else:
                    await stop(stream)
        finally:
            streams.drop()

    @asynccontextmanager
    async def _inbox(self, transfer):
        inbox = self._inboxes[transfer] = Inbox()
        try:
            yield inbox
        finally:
            del self._inboxes[transfer]
            await inbox.refuse()

    def _claim(self, transfer):
        if transfer in self._used:
            raise Malformed("an id that another operation had")
        self._used.add(transfer)

    # --- What the other side starts ---

    async def _serve(self, control) -> bool:
        """Runs one operation. False if it came to nothing."""
        taken = broken = False
        try:
            taken = await self._handle(control)
        except Malformed as e:
            broken = True
            self.peer.report({"event": "ended", "by": "Malformed", "what": str(e)})
        except Lost:
            pass
        finally:
            control.drop()
            # Before this side says so: the other peer may start the next one then (§4.2, rule 3).
            self._open -= 1
            if not self._open:
                self._quiet.set()
            await (control.refuse() if broken else control.finish())
        return taken

    async def _handle(self, control) -> bool:
        from .receive import Serving, opens, tell_status  # they need this module

        control.greeted(self.negotiated)
        message = await control.hear(frames.FIRST_MESSAGE)
        if message["type"] == "delivery_check":
            await tell_status(self.peer, control, self.negotiated.peer_id, message)
            return False
        if message["type"] == capability.X_PEERDROP_HOLD:
            return await self._answer_hold(control, message)
        transfer = opens(message)
        self._claim(transfer)
        reason = "busy"
        if self.takes and not self._ending.is_set():
            async with self._inbox(transfer) as inbox:
                serving = Serving(self.peer, self.conn, control, inbox)
                serving.agreed(self.negotiated)
                serving.number, serving.initiator = self._invited, self.initiator
                serving.previews = self.previews
                if message["type"] == "offer" and "x-peerdrop-hold" in message:
                    id = message["x-peerdrop-hold"]
                    if placement := self._ready.pop((id, message["delivery_id"]), None):
                        self.peer.let_in(self.conn)
                        over, reason = await self.peer.pickups.take(serving, message, placement)
                    else:
                        if grant := self._reserved.pop(id, None):
                            self.peer.let_in(self.conn)
                        over, reason = await serving.upload(message, grant)
                else:
                    if message["type"] == "offer":
                        self._invited = None
                    over, reason = await serving.operate(message)
            if not reason:
                return over
            self.peer.report({"event": "declined", "from": serving.from_id, "reason": reason})
        await control.say({"type": "decline", "transfer_id": transfer, "reason": reason})
        return False

    async def _answer_hold(self, control, message) -> bool:
        """As the sender, answers a recipient that gives a permission or takes it back; as the holder, a
        sender that asks for room; as the recipient, a holder that has a file, and the sender that asks
        for the result (§11.11). A session that is ending gives no answer."""
        if self._ending.is_set():
            return False
        peer, recipient = self.peer, self.negotiated.peer_id
        where = room.address_of(self.conn)
        reply, placement = await peer.pickups.answer(message, recipient, where)
        if placement:
            if len(self._ready) >= REFUSED:
                self._ready.clear()
            self._ready[message["hold_id"], message["pickup_id"]] = placement
        if reply:
            await control.say(reply)
            return reply["state"] != "later"
        if message["op"] in room.OPS:
            reply, reserved = await peer.room.answer(
                message, peer.id, recipient, where, self._decide_hold, peer.hold_free
            )
            if reply:
                if message["op"] == "reserve" and reply["state"] in ("reserved", "partial"):
                    if len(self._reserved) >= REFUSED:
                        self._reserved.clear()
                    self._reserved[message["hold_id"]] = message
                    reply["upload_id"] = message["upload_id"]
                    rates = [
                        peer.room.rates[k] for k in (None, (recipient, message["hold_id"])) if k in peer.room.rates
                    ]
                    if rates:
                        reply["max_rate"] = min(rates)
                elif message["op"] == "stop":
                    self._reserved.pop(message["hold_id"], None)
                await control.say(reply)
                # A sender renews its standby as long as its direct attempt runs.
                reserved |= (reply["op"], reply["state"]) == ("commit", "standby")
            return reserved
        known = bool(peer.trust.paired(recipient))
        reply = peer.holds.answer(message, peer.id, recipient, known)
        if reply:
            await control.say(reply)
        # For a stranger nothing was done, whatever the reply says.
        return known and bool(reply) and reply["state"] != "denied"

    async def _decide_hold(self, request):
        """The app's answer, or none once the sender is gone."""
        asked, gone = asyncio.ensure_future(self.peer.hold(request)), asyncio.ensure_future(self.conn.closed())
        try:
            await asyncio.wait({asked, gone}, return_when=asyncio.FIRST_COMPLETED)
            if not asked.done():
                raise TimeoutError
            return asked.result()
        finally:
            asked.cancel()
            gone.cancel()

    # --- What this side starts ---

    @asynccontextmanager
    async def _operation(self):
        """A control stream, once fewer than `most` of them run."""
        async with self._slots:
            if self._ending.is_set():
                raise Lost
            try:
                control = Control(await self.conn.open_bi())
            except iroh.IrohError as e:
                raise Lost from e
            control.greeted(self.negotiated)
            try:
                yield control
            except Malformed:
                await control.refuse()
                raise
            finally:
                await control.finish()
                # Until the other peer finished its side too, it counts this one as open.
                with suppress(TimeoutError, Lost, Malformed):
                    async with asyncio.timeout(FAREWELL):
                        while True:
                            await control.hear()
                control.drop()

    async def push(
        self, paths=(), text=None, pipe=None, delivery=None, digests=False, token=None, wishes=None, intent=None
    ) -> dict:
        """Sends like `send.push`, over this connection, with its own consent, proof and results.
        `wishes`, a `pause.Stops`, stops this transfer and no other."""
        from . import send

        sending = await send.offering(self.peer, paths, text, pipe, delivery, digests, intent)
        await sending.attempt(self.run_sending(sending, token, wishes))
        return sending.report()

    async def run_sending(self, sending, token=None, wishes=None):
        if wishes:
            sending.wishes = self.peer.hears(wishes)
        sending.use(self.conn, self.negotiated, self.initiator)
        self._claim(sending.transfer)
        async with self._operation() as control:
            sending.control = control
            await sending.prepare(token)
            await sending.run()

    async def settle_holding(self) -> bool:
        """As the recipient, tells the other peer what the person chose with `Peer.holds` (§11.11):
        what was taken back, and the permission for each holder. True once it confirmed all of it;
        else call this again when the two next meet. It leaves out `any` unless the route policy is
        `auto`."""
        self.negotiated.require(capability.X_PEERDROP_HOLD)
        peer, confirmed = self.peer, True
        seed, findable = peer.store.secret_key(), peer.route_policy == "auto"
        for request in peer.holds.due(seed, peer.id, self.negotiated.peer_id, findable):
            confirmed &= peer.holds.settled(request, await self._ask_hold(request))
        return confirmed

    async def _ask_hold(self, request) -> dict | None:
        async with self._operation() as control:
            await control.say(request)
            try:
                reply = await control.hear(frames.FIRST_MESSAGE)
            except Ended:  # it finished the stream without one
                return None
            if reply["type"] != capability.X_PEERDROP_HOLD:
                raise Malformed("not a reply to this")
            return reply

    async def upload_hold(self, id, snapshot, source, *, standby=False, wishes=None):
        """Explicit consent for this upload or resume. Never reserves again after a possible commit.

        `standby`: this sender tries the recipient directly meanwhile (§11.11). It then goes on with
        `commit_hold`, also if this returns `reserved`: the holder has the file, but does not know
        standby, so it was not told yet that the file is whole. `wishes`, a `pause.Stops`, stops this
        upload. After a `pause` the holder keeps what arrived for a while."""
        from .send import Sending
        from .upload import SealedReader

        self.negotiated.require(capability.X_PEERDROP_HOLD)
        placements = self.peer.placements
        p = placements.all()[id]
        if p["holder"] != self.negotiated.peer_id:
            raise ValueError("a placement at another holder")
        if p.get("commit_sent") and p["state"] in ("reserved", "standby"):
            return await self.commit_hold(id, standby=standby)
        if p.get("commit_sent") or p.get("confirmed") or p["state"] == "stopping":
            return await self.settle_hold(id)
        due = placements.due(id)
        if not due or due["op"] == "stop":
            return await self.settle_hold(id)
        if due["op"] == "status":
            status = await self._ask_hold(due)
            if not placements.heard(due, status):
                return None
            if placements.all()[id]["state"] != "reserved":
                return await self.settle_hold(id)
            if p.get("uploaded"):
                return await self.commit_hold(id, standby=standby)
        request = p["request"]
        reply = await self._ask_hold(request)
        if not reply or not placements.heard(request, reply):
            return None
        if placements.all()[id]["state"] != "reserved":
            return placements.all()[id]["state"]
        if reply.get("upload_id") != request["upload_id"] or reply["state"] not in ("reserved", "partial"):
            return None
        item = {"kind": "file", "id": "0", "path": "0", "size": request["sealed_bytes"]}
        offer = {
            "type": "offer",
            "transfer_id": secrets.token_urlsafe(16),
            "delivery_id": request["upload_id"],
            "x-peerdrop-hold": id,
            "items": [item],
        }
        seed = self.peer.store.secret_key()

        def open_file():
            return SealedReader(lambda: placements.segments(id, seed, snapshot, source))

        sending = Sending(self.peer, offer, {"0": open_file}, False)
        await sending.attempt(self.run_sending(sending, wishes=wishes))
        if not sending.whole.get("0") or sending.results.get("0", {}).get("status") != "saved":
            return None
        placements.uploaded(id)
        return await self.commit_hold(id, standby=standby)

    async def commit_hold(self, id, *, standby=False) -> str | None:
        """As the sender, after the whole upload: what the holder does with the file. With `standby` it
        does not present it for 60 seconds, so call this about every 20 while the direct attempt runs.
        Without, it presents it from now on, and that is for good. Its state after that, or None
        without a reply. After a direct save, or a no of the recipient's person, stop it instead."""
        placements = self.peer.placements
        if placements.all()[id]["holder"] != self.negotiated.peer_id:
            raise ValueError("a placement at another holder")
        commit = placements.commit(id, standby=standby)
        if commit and not placements.heard(commit, await self._ask_hold(commit)):
            return None
        if placements.all()[id]["state"] == "stopping":
            return await self.settle_hold(id)
        return placements.all()[id]["state"]

    async def settle_hold(self, id: str) -> str | None:
        """As the sender, tells the other peer, a holder, what is due for a placement of
        `Peer.placements`: asks for room, asks how it is, or stops it (§11.11). Its state after that.
        None without a reply: the holder may have reserved room all the same, so call this again, with
        growing waits, or stop it."""
        self.negotiated.require(capability.X_PEERDROP_HOLD)
        placements = self.peer.placements
        if placements.all()[id]["holder"] != self.negotiated.peer_id:
            raise ValueError("a placement at another holder")
        while request := placements.due(id):
            reply = await self._ask_hold(request)
            if not reply or not placements.heard(request, reply):
                return None
            if reply["state"] == "partial" and placements.all()[id].get("commit_sent"):
                commit = placements.commit(id)
                if commit and not placements.heard(commit, await self._ask_hold(commit)):
                    return None
            if placements.all()[id]["state"] != "stopping":
                break
        return placements.all()[id]["state"]

    async def hold_result(self, id: str) -> str:
        """As the sender, asks the other peer, the recipient of a placement of `Peer.placements`, how it
        ended there. Its state after that. A recipient that has no result says nothing about the file."""
        self.negotiated.require(capability.X_PEERDROP_HOLD)
        placements = self.peer.placements
        if placements.all()[id]["request"]["recipient"] != self.negotiated.peer_id:
            raise ValueError("a placement for another recipient")
        request = {"type": capability.X_PEERDROP_HOLD, "op": "status", "hold_id": id, "sender": self.peer.id}
        reply = await self._ask_hold(request)
        if reply and reply.get("state") == "ended":
            placements.heard(request, reply)
        return placements.all()[id]["state"]

    async def deliver_hold(self, sender: str, hold_id: str) -> str | None:
        """As the holder, one whole attempt to give a file of `Peer.room` to the other peer, its
        recipient. Returns the result that it signed, `later`, or None without a reply. After the last
        two call this again, with growing waits, until the deadline."""
        from .send import Sending

        self.negotiated.require(capability.X_PEERDROP_HOLD)
        rooms = self.peer.room
        request = rooms.present(sender, hold_id, self.negotiated.peer_id)
        if isinstance(request, str):
            return request
        try:
            said = rooms.presented(request, await self._ask_hold(request))
            if said != "ready":
                return said
            with rooms.delivering(request) as (path, wishes):
                if not path:
                    return "later"  # another session gives it, or it was stopped meanwhile
                offer = {
                    "type": "offer",
                    "transfer_id": secrets.token_urlsafe(16),
                    "delivery_id": request["pickup_id"],
                    "x-peerdrop-hold": hold_id,
                    "items": [{"kind": "file", "id": "0", "path": "0", "size": path.stat().st_size}],
                }
                sending = Sending(self.peer, offer, {"0": lambda: path.open("rb")}, False)
                watch = asyncio.create_task(rooms.watch())
                try:
                    await sending.attempt(self.run_sending(sending, wishes=wishes))
                finally:
                    watch.cancel()
                # However that went, only the recipient's word counts, also at the deadline.
                said = rooms.presented(request, await self._ask_hold(request))
        except Lost:
            return None
        return "later" if said == "ready" else said

    async def check(self, delivery) -> dict:
        """What the other side knows of a delivery, like `send.check`. It may be one that this
        connection carries."""
        from . import send

        self.negotiated.require("delivery")
        async with self._operation() as control:
            return await send.asked(control, delivery)

    async def fetch(self, into, token=None, delivery=None, accept_new=False, choose=None, wishes=None) -> dict:
        """Takes a share like `pull.fetch`, over this connection."""
        from . import pull

        fetching = pull.Fetching(self.peer, self.negotiated.peer_id, token, into, delivery)
        fetching.accept_new, fetching.choose = accept_new, choose
        fetching.wishes = wishes or fetching.wishes
        await fetching.attempt(self.run_fetching(fetching))
        return fetching.out

    async def run_fetching(self, fetching):
        transfer = secrets.token_hex(16)
        self._claim(transfer)
        async with self._operation() as control, self._inbox(transfer) as inbox:
            await fetching.run(self.conn, control, inbox, self.negotiated, self.initiator, transfer)
