"""The side that connects: greets, offers, and sends what is taken (§6.2, §7.2, §7.6)."""

import asyncio
import io
import os
import secrets
import threading
import time
from bisect import bisect_left
from contextlib import suppress

from blake3 import blake3
from iroh import iroh_ffi as iroh

from .. import peer as shared
from .. import rules
from ..rules import Declined, Lost, Malformed
from . import (
    answers,
    bao,
    batch,
    capability,
    frames,
    hello,
    manifest,
    meet,
    messages,
    packed,
    pake,
    route,
    text_intent,
    token,
)
from . import link as links
from .data import Header
from .manifest import Gathered, Paged
from .negotiated import NO_ROUTE, Unsupported, greet
from .offer import over_a_cap
from .pause import CROSSING, EVERY, Board, Stop, Stops, Told, heard
from .persistent import Session, one_of
from .session import Control, race, refuse_others, stands_still


async def push(
    peer,
    link,
    paths=(),
    text=None,
    pipe=None,
    delivery=None,
    about=shared.ABOUT,
    code=None,
    digests=False,
    intent=None,
) -> dict:
    """Sends files and folders, a short text, and a pipe: a name and an open, unbuffered file.
    `peer.pause` and `peer.cancel_items` stop some of them once the receiver accepted.
    `about` holds the labels it greets with, and is empty when nobody may know who this is (§4.1).

    It never raises for what the other peer did. The result holds how each item ended, as far as
    this side knows (§6.8): `items`, `cancelled`, and where they apply `declined` and `error`.

    `code`, from `code.parse`, proves to the other peer that this one was invited (§11.2). It then
    greets without `about`, and the result holds the `number` that both devices show. That is an
    experiment without an outside review of its cryptography: only a person turns it on.

    One attempt. After a cut, the same `delivery` goes on where the receiver stopped. `resumed`
    holds the bytes of each item that the receiver had already. With `digests`, the receiver can
    also repair what it has of a file, up to `bao.MOST` bytes, group by group (§7.4).

    `intent` is the button that the person chose for `text`: "text", "clipboard" or "url" (§11.10).
    It goes only with `peer.metadata` and to a peer that lists it, and only if the text fits it.
    """
    sending = await offering(peer, paths, text, pipe, delivery, digests, intent)
    conn = control = others = None
    closing = frames.DONE

    async def work():
        nonlocal conn, control, others
        labels = about
        if code:
            sending.code, labels = code, {}
            sending.w = await asyncio.to_thread(pake.password, capability.X_SHORT_CODE, code.text)
        reachable = await links.reachable(link, route.POLICIES[peer.route_policy])
        conn = await peer._connect(reachable, frames.ALPN)
        control = sending.control = Control(await conn.open_bi())
        negotiated = await sending.greet(conn, labels)
        if negotiated.has("multi_transfer"):
            number = sending.number
            async with one_of(Session(peer, conn, control, negotiated, True, number, False)) as s:
                await s.run_sending(sending, link.token)
            return
        others = asyncio.create_task(refuse_others(conn))
        await sending.prepare(link.token)
        await sending.run()
        await control.finish()

    try:
        closing = await sending.attempt(work())
    finally:
        if others:
            others.cancel()
        if control:
            control.drop()
        if conn:
            conn.close(closing, b"")
    return sending.report()


async def offering(peer, paths, text, pipe, delivery, digests, intent=None) -> "Sending":
    """A new attempt to send these."""
    left_out = []
    keep = capability.metadata(peer.metadata)
    items, sources = await asyncio.to_thread(gather, paths, text, pipe, keep, left_out)
    for item in items:
        if item["id"] == "text" and text is not None:
            hinted = item | {"mime": "text/plain", "x-text-intent": intent}
            if text_intent.action(hinted, text.encode()):
                item |= hinted
    if digests:
        await asyncio.to_thread(add_digests, items, sources)
    offer = {
        "type": "offer", "transfer_id": secrets.token_hex(16),
        "delivery_id": delivery or secrets.token_hex(16), "items": items,
    }  # fmt: skip
    sending = Sending(peer, offer, sources, retry=delivery is not None)
    sending.left_out = [str(path) for path in left_out]
    return sending


async def check(peer, link, delivery, about=shared.ABOUT) -> dict:
    """What the receiver knows of a delivery (§9.5): its `state`, and once that is `ended` the
    result of each item in `items`, by id. `unconfirmed` is what the receiver can't prove, and then
    a person decides about another copy. So is an item that is not there: its page never came.

    It raises what went wrong: `Lost`, `Declined`, `Malformed`, or `Unsupported`.
    """
    reachable = await links.reachable(link, route.POLICIES[peer.route_policy])
    conn = await peer._connect(reachable, frames.ALPN)
    control = others = None
    closing = frames.DONE
    try:
        control = Control(await conn.open_bi())
        negotiated = await greet(conn, control, hello.ours(about, peer.route_policy))
        negotiated.require("delivery")
        control.greeted(negotiated)
        if negotiated.has("multi_transfer"):
            async with one_of(Session(peer, conn, control, negotiated, True, takes=False)) as s:
                return await s.check(delivery)
        others = asyncio.create_task(refuse_others(conn))
        answer = await asked(control, delivery)
        await control.finish()
        return answer
    except Malformed:
        closing = frames.PROTOCOL_ERROR
        raise
    except iroh.IrohError as e:
        raise Lost from e
    finally:
        if others:
            others.cancel()
        if control:
            control.drop()
        conn.close(closing, b"")


async def asked(control, delivery) -> dict:
    """Asks on `control`, and puts the answer together."""
    await control.say({"type": "delivery_check", "delivery_id": delivery})
    pages = await statuses(control, delivery)
    items = [i for page in pages for i in page.get("items", ())]
    for item in items:
        if item["status"] == "unknown":
            item["status"] = "unconfirmed"
    return {"state": pages[0]["state"], "items": {i["id"]: i for i in items}}


async def statuses(control, delivery) -> list[dict]:
    """The pages of an answer. Of one that breaks off, those before that still count (§6.5)."""
    pages = []
    seen = 0
    while not pages or len(pages) < pages[0].get("total_pages", 1):
        try:
            page = await control.hear(frames.FIRST_MESSAGE)
            answers.check_status([*pages, page], delivery)
            if "page_index" in page:
                seen += len(page["items"])
                if seen > control.negotiated.limits["max_total_items"]:
                    raise Malformed("more items than this peer takes")
        except (Malformed, Lost, iroh.IrohError):
            if not pages:
                raise
            break
        pages.append(page)
    return pages


def gather(paths, text, pipe, keep=(), left_out=None) -> tuple[list[dict], dict]:
    """The items to offer, and behind each id what opens its content. `keep` and `left_out` are
    as in `collect`."""
    most = hello.OURS["max_total_items"]
    collect = shared.collect
    items, files = collect(paths, most=most, keep=keep, left_out=left_out) if paths else ([], {})
    offered = {i["id"]: i for i in items}

    def opener(file, item):
        def open_it():
            f = open(file, "rb")
            try:
                shared.still_there(file)
                stat = os.fstat(f.fileno())
                if (stat.st_size, shared.modified_ms(stat)) != (item["size"], item.get("modified_ms")):
                    raise OSError("the file changed")
            except OSError:
                f.close()
                raise
            return f

        return open_it

    sources = {id: opener(file, offered[id]) for id, file in files.items()}
    if text is not None:  # v2 has no text item (§6.1)
        data = text.encode()
        taken = {i["path"] for i in items}
        names = ("message.txt", *(f"message-{n}.txt" for n in range(2, len(items) + 3)))
        path = next(name for name in names if name not in taken)
        items.append({"id": "text", "kind": "file", "path": path, "size": len(data)})
        sources["text"] = lambda: io.BytesIO(data)
    if pipe:
        name, stream = pipe
        if not rules.path_ok(name, windows=False):
            raise ValueError(f"PeerDrop cannot carry this name: {name!r}")
        items.append({"id": "pipe", "kind": "file", "path": name, "seekable": False})
        sources["pipe"] = lambda: stream
    if not items:
        raise ValueError("there is nothing to send")
    return items, sources


def add_digests(items, sources):
    for item in items:
        if item["kind"] == "file" and item.get("size", bao.MOST + 1) <= bao.MOST:
            with sources[item["id"]]() as f:
                digest = blake3()
                remaining = item["size"]
                while data := f.read(min(rules.CHUNK, remaining + 1)):
                    remaining -= len(data)
                    if remaining < 0:
                        raise OSError("the file grew")
                    digest.update(data)
                if remaining:
                    raise OSError("the file got shorter")
                item["blake3"] = digest.hexdigest()


class Sending:
    # Set once connected, before anything reads them.
    conn: iroh.Connection
    control: Control
    w: bytes  # with a code only
    # With `pages` only: the pages of its answers.
    accepts: Gathered
    completes: Gathered

    def __init__(self, peer, offer, sources, retry):
        self.peer, self.offer, self.sources, self.retry = peer, offer, sources, retry
        self.transfer = offer["transfer_id"]
        self.declined = self.error = None
        self.code = self.number = None
        self.paired = None  # what is kept of the other peer; unpairing it stops this
        self.token = None  # the id of the token that pays for this; revoking it stops this too
        self.spend = lambda accepted: None  # before the first byte leaves
        self.previews = None  # in a fetch with x-preview, what the receiver may still see (§11.5)
        self.whole = {}  # each accepted item, and whether it was sent to its end
        self.results = {}
        self.wishes, self.seen = peer._wishes(), 0  # what this side's person stops
        # What either side stopped, and what this side did on its own, as the receiver has no
        # `pause`.
        self.stops, self.skips = Stops(), Stops()
        self.board = Board(self.transfer)
        self.offered = {i["id"] for i in offer["items"]}
        self.items = {i["id"]: i for i in offer["items"]}
        self.told = Told({i["id"]: i.get("size") for i in offer["items"]})
        self.moved = 0  # changes whenever something leaves
        self.resumed = {}
        self.ranged = {}  # each item that goes in ranges, and how many are asked for and not sent
        self.coverage = {}
        self.trees = {}  # the outboard of each of these
        self.turns = asyncio.Queue()  # what is to be sent: an item, and its want or one range
        self.pages = None  # of an offer that does not fit one frame
        self.writing = False  # whether a frame of the offer is on its way out
        self.exec_omitted = set()  # ids offered without their execute bit
        self.left_out = []  # links and special files that were not offered, for the person

    async def attempt(self, work) -> int:
        """Does `work`, and notes why it failed. Returns the code that ends its connection."""
        try:
            await work
        except Malformed as e:
            self.error = f"broken protocol: {e}"
            return frames.PROTOCOL_ERROR
        except Declined as e:
            self.declined = e.reason
        except (Unsupported, ValueError) as e:
            self.error = str(e)
        except (Lost, iroh.IrohError):
            self.error = "connection_lost"
        return frames.DONE

    async def greet(self, conn, about):
        ours = hello.ours(about, self.peer.route_policy, self.peer.compress, self.peer.small_batch)
        ours["capabilities"] += capability.metadata(self.peer.metadata)
        if self.code:
            ours = meet.greeting(ours)
        negotiated = await greet(conn, self.control, ours)
        self.control.greeted(negotiated)
        if self.code:
            negotiated.require(capability.X_SHORT_CODE)
            them, codes = negotiated.peer_id, self.peer.codes
            self.number = await meet.join(self.control, codes, self.peer.id, them, self.code, self.w)
        self.use(conn, negotiated, True)
        return negotiated

    def use(self, conn, negotiated, initiator):
        """`initiator`: whether this side connected, which a proof covers (§8.3)."""
        self.conn, self.negotiated, self.initiator = conn, negotiated, initiator
        self.paired = self.peer.trust.paired(negotiated.peer_id)

    def leave_out(self):
        """What the other peer does not list and a file is the same without: a hint (§11.10) and
        an execute bit, of which the person hears (§11.4)."""
        if not self.negotiated.has(capability.X_TEXT_INTENT):
            for item in self.offer["items"]:
                item.pop("x-text-intent", None)
        if not self.negotiated.has(capability.X_EXEC_MODE):
            self.exec_omitted = {i["id"] for i in self.offer["items"] if i.pop("x-exec", None)}

    async def prepare(self, link_token):
        """Makes the offer fit for `control`. Nothing was sent yet."""
        self.leave_out()
        # Never sent to a peer that would read it as malformed (§4.4, §11.4).
        for name in messages.needs(self.offer):
            self.negotiated.require(name)
        if link_token:
            # An offer without its proof would be another request (§4.4).
            self.negotiated.require("token")
            self.offer["auth"] = token.auth(
                link_token,
                self.negotiated.theirs["challenge"],
                self.negotiated.peer_id,
                self.peer.id,
                self.initiator,
                await self.control.number(),
                self.offer,
            )
        if not await route.reached(self.conn, route.PAYLOAD_PATH, self.negotiated.routes.payload_on):
            raise Unsupported(NO_ROUTE)
        await self.lay_out()

    async def lay_out(self):
        """Cuts the offer in pages if it does not fit one frame. It raises for one that the other
        peer can't take."""
        self.limits = self.negotiated.limits
        items = self.offer["items"]
        if over_a_cap(items, self.limits):
            raise Declined("too_large")
        try:
            self._fits_one_frame(items)
        except ValueError:
            if not self.negotiated.has("paged_manifest"):
                raise
            self.pages = await asyncio.to_thread(Paged, self.offer, self.limits)
            self.accepts = Gathered(self.offer, every=False, fits=answers.fits)
            self.completes = Gathered(self.offer, every=True)

    def _fits_one_frame(self, items):
        if len(items) > self.negotiated.most_in_one_frame():
            raise ValueError("more files than one transfer can list: send fewer at once")
        frames.encode(self.offer, self.control.limits)
        # The longest answer has to fit too.
        worst = [{"id": i["id"], "status": "failed", "reason": "hash_mismatch"} for i in items]
        worst = {"type": "complete", "transfer_id": self.transfer, "items": worst}
        frames.encode(worst, self.control.limits)

    async def run(self):
        who, _ = await race(offered=self._propose(), user_cancelled=self._over())
        if who == "user_cancelled":
            self.stops.add(Stop("cancel"))
            if not self.control.writing:  # no word fits behind half a frame
                await self._withdraw(who)
            return
        who, answer = await race(
            answer=self._answer(),
            user_cancelled=self._over(),
            timeout=self._no_answer(),
        )
        if who != "answer" and self.control.writing:  # a preview is half out: no word fits behind it
            if who == "user_cancelled":
                self.stops.add(Stop("cancel"))
            else:
                self.error = who
        elif who != "answer":
            await self._withdraw(who)
        elif answer["type"] == "accept" and (self.wishes.halt() == "cancel" or self._ways().ended()):
            await self._withdraw("user_cancelled", answer)
        elif answer["type"] == "accept":
            try:
                self.spend(i["id"] for i in answer["items"])
            except Declined as e:
                self.error = e.reason  # the token went meanwhile
                return
            await self._stream(answer)

    async def _over(self):
        """Returns once what let this go on is gone, or the person cancelled it all."""
        wished = self.wishes.until(lambda: self.wishes.halt() == "cancel")
        await race(ways=self._ways().wait(), wished=wished)

    def _ways(self) -> shared.Ways:
        return shared.Ways(self.peer, self.token, self.paired)

    async def _cancel_when_over(self):
        await self._over()
        self.wishes.add(Stop("cancel"))

    async def _propose(self):
        """Sends the offer, and all its pages (§6.5). Page 0 waits for its `manifest_ack`; later
        pages are pipelined up to `manifest.PIPELINE_WINDOW` pages in flight."""
        if not self.pages:
            try:
                async with asyncio.timeout(frames.DATA):
                    await self.control.say(self.offer)
            except TimeoutError:
                raise Lost from None
            return
        pages = self.pages
        try:
            async with asyncio.timeout(frames.DATA):
                await self.control.say(pages.messages[0])
                heard = await self._next()
        except TimeoutError:
            raise Lost from None
        if heard["type"] == "decline":
            raise Declined(heard["reason"])
        start = pages.after(0, heard)
        if start < len(pages.messages):
            await self._pipeline_pages(pages, start)

    async def _pipeline_pages(self, pages: Paged, start: int, window: int | None = None):
        """Sends pages `start..len(pages.messages)` with at most `window` unacknowledged pages in
        flight, reading their `manifest_ack`s (or `decline`) concurrently (§6.5)."""
        limit = manifest.PIPELINE_WINDOW if window is None else max(1, window)
        slots = asyncio.Semaphore(limit)
        sent_count = start

        async def send_rest():
            nonlocal sent_count
            for index in range(start, len(pages.messages)):
                await slots.acquire()
                sent_count = index + 1
                await self.control.say(pages.messages[index])

        async def read_acks():
            for expected in range(start, len(pages.messages)):
                try:
                    async with asyncio.timeout(frames.DATA):
                        heard = await self._next()
                except TimeoutError:
                    raise Lost from None
                if heard["type"] == "decline":
                    raise Declined(heard["reason"])
                if expected >= sent_count:
                    raise Malformed("an acknowledgement before its page was sent")
                pages.after(expected, heard)
                slots.release()

        sender = asyncio.create_task(send_rest())
        reader = asyncio.create_task(read_acks())
        try:
            done, _ = await asyncio.wait({sender, reader}, return_when=asyncio.FIRST_COMPLETED)
            if reader in done:
                reader.result()
                await sender
            else:
                error = sender.exception()
                if error is None:
                    await reader
                else:
                    # The receiver may have declined and closed the stream before our last write.
                    try:
                        async with asyncio.timeout(1):
                            await reader
                    except (TimeoutError, Lost):
                        raise error from None
        except BaseException:
            sender.cancel()
            reader.cancel()
            await asyncio.gather(sender, reader, return_exceptions=True)
            raise

    async def _no_answer(self):
        """Returns when the receiver's time is over. What it has already may take it longer to hash
        than a person gets: that has a clock of its own (§3.4)."""
        until, last = time.monotonic() + frames.WAIT, 0
        while time.monotonic() < until:
            await asyncio.sleep(1)
            if self.told.total != last:
                last, until = self.told.total, max(until, time.monotonic() + frames.HASHING)

    async def _next(self) -> dict:
        while True:
            message = await self.control.hear()
            if message.get("transfer_id") != self.transfer:
                raise Malformed("another transfer")
            if message["type"] != "progress":
                return message
            self.told.hear(message)  # only advice

    async def _answer(self) -> dict:
        """The answer to the offer, with the entries of all its pages."""
        kind, last = None, False
        while not last:
            message = await self._next()
            if message["type"] == "manifest_ack" and self.stops.halt() and not kind:
                continue  # it crossed the cancel
            if message["type"] == "x-preview_request" and self.previews and not kind:
                for id in message["items"]:
                    item = self.items.get(id, {})
                    # Only a file of this offer, whatever is behind another kind.
                    opener = self.sources.get(id) if item.get("kind") == "file" else None
                    answer = await self.previews.answer(self.transfer, id, opener, item.get("size"))
                    await self.control.say(answer)
                continue
            if kind not in (None, message["type"]):
                raise Malformed("half an answer, and then another")
            kind = message["type"]
            match kind:
                case "accept" if self.pages:
                    last = self.accepts.add(message)
                case "accept":
                    answers.check_accept(message, self.offer)
                    last = True
                case "complete":
                    last = self._completed(message)
                case "decline":
                    raise Declined(message["reason"])
                case _:
                    raise Malformed("not an answer")
        if kind == "accept":
            message["items"] = self.accepts.entries if self.pages else message["items"]
            # A folder is over as soon as it is accepted.
            folders = {i["id"] for i in self.offer["items"] if i["kind"] == "dir"}
            self.whole = {i["id"]: i["id"] in folders for i in message["items"]}
        return message

    def _completed(self, message) -> bool:
        """Notes these results, and says whether they are the last."""
        if self.pages:
            last = self.completes.add(message)
        else:
            answers.check_complete(message, self.offer)
            last = True
        self.results |= {i["id"]: i for i in message["items"]}
        return last

    async def _word(self) -> bool:
        """The receiver's next word after `accept`: True for its results, False for a stop of
        items or of all, which they follow."""
        while (message := await self._next())["type"] in ("complete", "range_request"):
            if message["type"] == "range_request":
                self._more_ranges(message)
            elif self._completed(message):
                return True
        self.stops.add(heard(message, self.transfer, self.offered))
        return False

    def _more_ranges(self, message):
        id = message["item_id"]
        if id not in self.ranged:
            raise Malformed("ranges of an item that was not accepted with ranges")
        item = next(i for i in self.offer["items"] if i["id"] == id)
        answers.check_ranges(message["ranges"], item)
        if not self.stops.halt_of(id):  # else they crossed
            self._send_ranges(item, message["ranges"])

    def _send_ranges(self, item, ranges):
        open_ = self.ranged[item["id"]] = self.ranged.get(item["id"], 0) + len(ranges)
        if open_ > 2 * bao.MAX_RANGES:
            raise Malformed("too many ranges at once")
        for range_ in ranges:
            self.turns.put_nowait((item, range_))

    async def _say_cancel(self, reason):
        await self.control.say({"type": "cancel", "transfer_id": self.transfer, "reason": reason})

    async def _withdraw(self, reason, answer=None):
        """Takes the offer back before a stream is opened (§6.7, rules 4 and 5). `answer`: the
        `accept`, if it was read already."""
        if reason == "user_cancelled":
            self.stops.add(Stop("cancel"))
        else:
            self.error = reason
        with suppress(TimeoutError, Lost, Declined):
            await self._say_cancel(reason)
            if not answer:
                async with asyncio.timeout(CROSSING):
                    answer = await self._answer()
            if answer["type"] == "accept":
                # No stream is opened, and the receiver says how each item ended. It may ask for
                # more ranges before it hears of the cancel.
                self.stops.add(Stop("cancel"))
                self.ranged = {i["id"]: 0 for i in answer["items"] if "ranges" in i}
                async with asyncio.timeout(frames.LAST_WORD):
                    while not await self._word():
                        pass

    async def _stream(self, accept):
        """Sends the accepted files until the receiver says how they ended."""
        items = {i["id"]: i for i in self.offer["items"]}
        use_batch = self.negotiated.has(capability.X_SMALL_BATCH)
        small: list[tuple[dict, dict]] = []
        for want in accept["items"]:
            item = items[want["id"]]
            if "ranges" in want:
                if "x-peerdrop-hold" in self.offer:
                    raise Malformed("ranges on a sealed upload")
                self._send_ranges(item, want["ranges"])
            elif not self.whole[want["id"]]:
                if use_batch and batch.eligible(item, want):
                    small.append((item, want))
                else:
                    self.turns.put_nowait((item, want))
        if len(small) >= 2:
            for index, chunk in enumerate(batch.partition_batches(small)):
                self.turns.put_nowait(("batch", f"batch-{index}", chunk))
        else:
            for pair in small:
                self.turns.put_nowait(pair)
        jobs = {}  # only those that run, by item: there can be very many files

        async def send_some():
            while True:
                work_item = await self.turns.get()
                if len(work_item) == 3 and work_item[0] == "batch":
                    _, batch_id, chunk = work_item
                    chunk = [(i, w) for i, w in chunk if not self.stops.halt_of(i["id"])]
                    if not chunk:
                        continue
                    job = asyncio.create_task(self._send_batch(batch_id, chunk))
                    jobs.setdefault(None, set()).add(job)
                    await asyncio.wait({job})
                    jobs[None].discard(job)
                    if not jobs[None]:
                        del jobs[None]
                    continue
                item, want = work_item
                if self.stops.halt_of(id := item["id"]):
                    continue
                send = self._send_range if isinstance(want, tuple) else self._send_file
                job = asyncio.create_task(send(item, want))
                jobs.setdefault(id, set()).add(job)
                await asyncio.wait({job})
                jobs[id].discard(job)
                if not jobs[id]:
                    del jobs[id]

        at_once = self.limits["max_concurrent_streams"]
        senders = [asyncio.create_task(send_some()) for _ in range(at_once)]

        async def end_jobs(ids):
            tasks = [job for id in ids for job in jobs.get(id, ())]
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)

        async def end_stopped():
            halted = self.stops.halt()
            await end_jobs([id for id in jobs if halted or id is not None and self.stops.halt_of(id)])

        no_route = asyncio.create_task(
            route.lost(
                self.conn,
                self.negotiated.routes.payload_on,
                (self.negotiated.routes, self.wishes) if self.control.has("pause") else None,
            )
        )
        quiet = asyncio.create_task(stands_still(
            lambda: (self.moved, self.board.changes), lambda: frames.NO_CHANGE
        ))  # fmt: skip
        over = asyncio.create_task(self._cancel_when_over())
        # What this side tells of itself. Nothing waits for it: a peer that does not read must not hold up a stop.
        deadline, telling, whole = None, None, False
        try:
            while True:
                # Only a cancel still goes behind a pause of it all.
                waits = {}
                if self.stops.halt() != "cancel":
                    waits["wish"] = self.wishes.after(self.seen)
                if deadline:
                    waits["late"] = asyncio.sleep(max(0, deadline - time.monotonic()))
                else:
                    waits |= {"late": asyncio.shield(quiet), "look": asyncio.sleep(EVERY)}
                who, last = await race(word=self._word(), no_route=asyncio.shield(no_route), **waits)
                if who == "no_route":
                    self.error = NO_ROUTE
                    return
                if who == "look" and (not telling or telling.done()):
                    if telling and not telling.result():
                        who = "late"
                    else:
                        telling = asyncio.create_task(self.control.advise(self.board))
                if who == "late":
                    self.error = "timeout"
                if who == "late":
                    return
                if last is True and who == "word":
                    whole = True
                    return
                if who == "wish" and not await self._wish(deadline is not None, end_stopped, telling):
                    return
                await end_stopped()
                if self.stops.halt() and not deadline:
                    deadline = time.monotonic() + frames.LAST_WORD
        finally:
            others = (*senders, no_route, quiet, over)
            for task in others:
                task.cancel()
            await asyncio.gather(*others, return_exceptions=True)
            await end_jobs(jobs)
            if telling:
                if not whole:  # else the next transfer of this session needs whole frames
                    telling.cancel()
                await asyncio.gather(telling, return_exceptions=True)

    async def _wish(self, stopping, end_stopped, telling) -> bool:
        """Does what this side's person wants next. False if that ends the connection. The bytes end
        before the word, which goes behind `telling`."""
        stop = self.wishes.all[self.seen].within(self.offered)
        self.seen += 1
        if not stop or stopping and stop.halt == "pause":
            return True
        whole = stop.ids is None
        if self.control.has("pause") or whole and stop.halt == "cancel":
            self.stops.add(stop)
            await end_stopped()
            try:
                async with asyncio.timeout(frames.LAST_WORD):
                    if telling and not await telling:
                        raise TimeoutError
                    await self.control.say_stop(self.transfer, stop)
            except TimeoutError:
                self.error = "timeout"
                return False
        elif whole:
            self.stops.add(stop)
            self.error = "paused"  # the receiver only sees that the connection ends (§4.3)
            return False
        else:
            self.skips.add(stop)  # these end like a source that fails (§7.6)
        return True

    async def _outboard(self, item) -> bytes:
        def build():
            with self.sources[item["id"]]() as f:
                root, outboard = bao.outboard(f.read, item["size"])
            if root.hex() != item["blake3"]:
                raise OSError("the file changed")
            return outboard

        if item["id"] not in self.trees:
            self.trees[item["id"]] = in_thread(build)
        return await asyncio.shield(self.trees[item["id"]])

    def _sent_groups(self, item, range_):
        """Only successful writes count. A retry may fill an earlier gap. Nothing is dropped:
        sorted spans hold at most one entry per group that went out."""
        spans = self.coverage.setdefault(item["id"], [])
        start, end = range_
        # The spans that touch it are together, from the one before it.
        lo = max(0, bisect_left(spans, (start,)) - 1)
        hi = lo
        while hi < len(spans) and spans[hi][0] <= end:
            if spans[hi][1] >= start:
                start, end = min(start, spans[hi][0]), max(end, spans[hi][1])
            else:
                lo += 1
            hi += 1
        spans[lo:hi] = [(start, end)]
        self.whole[item["id"]] = spans == [(0, bao.groups(item["size"]))]

    async def _send_range(self, item, range_):
        """One range, with the hash pairs that prove it (§7.5)."""
        stream = None
        try:
            stream = await self.conn.open_uni()
            header = Header(self.transfer, item["id"], *bao.span(range_, item["size"]), 1)
            await stream.write_all(header.encode())
            try:
                outboard = await self._outboard(item)
                with await asyncio.to_thread(self.sources[item["id"]]) as f:
                    walk = bao.Walk(bytes.fromhex(item["blake3"]), item["size"], range_)
                    while walk.next():
                        if self.skips.halt_of(item["id"]):
                            raise OSError("it was stopped")
                        data = await asyncio.to_thread(checked_group, walk, outboard, f)
                        await stream.write_all(data)
                        self.moved += 1
                    self._sent_groups(item, range_)
            except OSError as e:
                self.peer.report({"event": "not_sent", "path": item["path"], "what": str(e)})
            await stream.finish()
            self.ranged[item["id"]] -= 1
        except asyncio.CancelledError:
            if stream:
                with suppress(iroh.IrohError):
                    await stream.reset(frames.DONE)
            raise
        except iroh.IrohError:
            self.ranged[item["id"]] -= 1  # the receiver stopped it, or the connection is gone

    async def _send_short_whole(self, item: dict):
        """Sends a header-only mode 0 stream so the receiver settles a skipped/unreadable item (§7.6)."""
        short = None
        try:
            short = await self.conn.open_uni()
            header = Header(self.transfer, item["id"], 0, item.get("size"))
            await short.write_all(header.encode())
            await short.finish()
        except asyncio.CancelledError:
            if short is not None:
                with suppress(iroh.IrohError):
                    await short.reset(frames.DONE)
            raise
        except iroh.IrohError:
            pass

    async def _send_batch(self, batch_id: str, chunk: list[tuple[dict, dict]]):
        """Sends a batch of small whole files on one mode 2 data stream (§11.9)."""
        stream = None
        failed_items: list[dict] = []

        def read_small(item: dict) -> bytes:
            with self.sources[item["id"]]() as f:
                data = f.read(item["size"] + 1)
            if len(data) != item["size"]:
                raise OSError("the file size changed")
            return data

        try:
            try:
                for item, _want in chunk:
                    if self.stops.halt():
                        if stream is not None:
                            with suppress(iroh.IrohError):
                                await stream.reset(frames.DONE)
                            stream = None
                        break
                    if self.stops.halt_of(item["id"]):
                        continue
                    if self.skips.halt_of(item["id"]):
                        failed_items.append(item)
                        continue
                    try:
                        data = await asyncio.to_thread(read_small, item)
                    except OSError as e:
                        self.peer.report({"event": "not_sent", "path": item["path"], "what": str(e)})
                        failed_items.append(item)
                        continue
                    if self.stops.halt():
                        if stream is not None:
                            with suppress(iroh.IrohError):
                                await stream.reset(frames.DONE)
                            stream = None
                        break
                    if self.stops.halt_of(item["id"]):
                        continue
                    if self.skips.halt_of(item["id"]):
                        failed_items.append(item)
                        continue
                    if stream is None:
                        stream = await self.conn.open_uni()
                        header = Header(self.transfer, batch_id, 0, None, mode=2)
                        await stream.write_all(header.encode())
                    record = batch.encode_record(item["id"], data)
                    self.whole[item["id"]] = True
                    await stream.write_all(record)
                    self.moved += 1
                if stream is not None:
                    await stream.write_all(batch.SENTINEL)
                    await stream.finish()
                    stream = None
            except iroh.IrohError:
                stream = None  # the receiver stopped this batch stream, or the connection is gone
            # Open short mode-0 failure streams only after the batch stream is finished so
            # this slot never exceeds `max_concurrent_streams` (§11.9 rule 7).
            for item in failed_items:
                if self.stops.halt():
                    break
                if self.stops.halt_of(item["id"]):
                    continue
                await self._send_short_whole(item)
                self.moved += 1
        except asyncio.CancelledError:
            if stream is not None:
                with suppress(iroh.IrohError):
                    await stream.reset(frames.DONE)
            raise

    async def _send_file(self, item, want):
        stream = source = None
        try:
            stream = await self.conn.open_uni()
            offset, hasher, failed, first, pack = want.get("offset", 0), blake3(), None, b"", None
            try:
                if self.skips.halt_of(item["id"]):
                    raise OSError("it was stopped")
                run = asyncio.to_thread if item.get("seekable", True) else in_thread
                source = await run(self.sources[item["id"]])

                def hashed(n):
                    self.board.hashed(item["id"], item["size"], n)

                if offset and not await run(starts_with, source, offset, want["prefix_blake3"], hasher, hashed):
                    offset, hasher = 0, blake3()
                    source.seek(0)
                left = item["size"] - offset if "size" in item else None
                # Its start tells whether it shrinks, and is sent first (§11.6).
                if (
                    left
                    and "x-peerdrop-hold" not in self.offer
                    and self.negotiated.has(capability.X_COMPRESS_ZSTD)
                    and packed.sample_name(item["path"])
                ):
                    first = await run(source.read, min(left, packed.SAMPLE))
                    pack = packed.Pack(left) if packed.worth_packing(item["path"], first) else None
            except OSError as e:
                offset, failed = 0, e
            self.resumed[item["id"]] = offset
            # Sent also when that failed: the receiver learns from a short stream which file
            # it will not get (§7.6).
            left = item["size"] - offset if "size" in item else None
            header = Header(self.transfer, item["id"], offset, left, zstd=bool(pack) and not failed)
            await stream.write_all(header.encode())
            try:
                if failed:
                    raise failed
                who, digest = await race(
                    sent=self._send_body(stream, source, hasher, left, first, pack, run),
                    skipped=self.skips.until(lambda: self.skips.halt_of(item["id"])),
                )
                if who == "skipped":
                    raise OSError("it was stopped")
                # Noted before the last bytes leave: from then on the file may have arrived.
                self.whole[item["id"]] = True
                await stream.write_all(digest)
            except OSError as e:
                self.peer.report({"event": "not_sent", "path": item["path"], "what": str(e)})
            await stream.finish()  # also after a source that failed: ended, not reset
            self.moved += 1
        except asyncio.CancelledError:
            if stream:
                with suppress(iroh.IrohError):
                    await stream.reset(frames.DONE)
            raise
        except iroh.IrohError:
            pass  # the receiver stopped reading this file, or the connection is gone
        finally:
            self.board.ended(item["id"])
            # Closing a pipe would wait for a read that hangs.
            if source and item.get("seekable", True):
                source.close()

    async def _send_body(self, stream, source, hasher, size, first, pack, run) -> bytes:
        """`first`: the start of the file, read already. With `pack`, one zstd frame of the file
        goes in place of its bytes (§11.6)."""
        # A buffered pipe's read(n) may wait for all n bytes. A producer
        # can be waiting for the receiver before it writes another burst.
        read = getattr(source, "read1", source.read) if size is None else source.read
        sent = 0
        while data := first or await run(read, rules.CHUNK):
            first = b""
            sent += len(data)
            if size is not None and sent > size:
                raise OSError("the file grew")
            hasher.update(data)
            if out := pack.push(data) if pack else data:
                await stream.write_all(out)
            self.moved += 1
        if size is not None and sent != size:
            raise OSError("the file got shorter")
        if pack:
            await stream.write_all(pack.end())
        return hasher.digest()

    def report(self) -> dict:
        def end(item):
            if not self.whole and not self.results:  # no answer, or a no
                return {"status": "cancelled" if cancelled else "not_delivered"}
            whole, result = self.whole.get(item["id"]), self.results.get(item["id"])
            halt = self.stops.halt_of(item["id"]) or self.skips.halt_of(item["id"])
            # Results without an `accept` are of an earlier attempt, and so are those that got lost.
            retry = self.retry or bool(self.results) and not self.whole
            return answers.claim(item, whole, result, halt, retry)

        cancelled = self.stops.halt() == "cancel"

        items = [{"id": i["id"], "path": i["path"], **end(i)} for i in self.offer["items"]]
        out = {"delivery_id": self.offer["delivery_id"], "items": items, "cancelled": cancelled}
        more: dict = {"resumed": {k: v for k, v in self.resumed.items() if v}}
        more |= {"declined": self.declined, "error": self.error, "number": self.number}
        more["left_out"] = self.left_out
        if self.exec_omitted:
            more["exec_not_sent"] = sum(
                i["id"] in self.whole and i["status"] in ("saved", "received", "unconfirmed")
                for i in items
                if i["id"] in self.exec_omitted
            )
        return out | {k: v for k, v in more.items() if v}


def starts_with(source, length, digest, hasher, hashed) -> bool:
    """Whether the first `length` bytes have this digest. `hasher` has read them then, and `hashed`
    hears how many so far."""
    total = length
    while length and (data := source.read(min(length, rules.CHUNK))):
        hasher.update(data)
        length -= len(data)
        hashed(total - length)
    return not length and hasher.hexdigest() == digest


def checked_group(walk, outboard, source) -> bytes:
    """One verified group and the pairs in front of it, in a single write (§7.5)."""
    pieces = []
    while part := walk.next():
        kind, at, length = part
        if kind == "pair":
            data = outboard[at : at + length]
        else:
            source.seek(at)
            data = source.read(length)
        if not walk.take(data):
            raise OSError("the file changed")
        pieces.append(data)
        if kind == "group":
            break
    return b"".join(pieces)


def in_thread(work, *args) -> asyncio.Future:
    """As `asyncio.to_thread`, but a pipe that says nothing does not keep the program alive."""
    loop = asyncio.get_running_loop()
    future = loop.create_future()

    def settle(method, value):
        if not future.done():
            method(value)

    def run():
        try:
            out = future.set_result, work(*args)
        except Exception as e:
            out = future.set_exception, e
        with suppress(RuntimeError):  # the loop is gone
            loop.call_soon_threadsafe(settle, *out)

    threading.Thread(target=run, daemon=True).start()
    return future
