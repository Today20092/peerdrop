"""The side that connects: greets, offers, and sends what is taken (§6.2, §7.2, §7.6)."""

import asyncio
import io
import os
import secrets
import threading
import time
from contextlib import suppress

from blake3 import blake3
from iroh import iroh_ffi as iroh

from .. import peer as shared
from .. import rules
from ..rules import Declined, Lost, Malformed
from . import answers, bao, capability, frames, hello, meet, pake, route
from . import link as links
from .data import Header
from .negotiated import Negotiated, Unsupported
from .offer import over_a_cap
from .session import Control, race, refuse_others, stands_still

NO_ROUTE = "no route that both devices allow"


async def push(
    peer, link, paths=(), text=None, pipe=None, delivery=None, about=shared.ABOUT, code=None,
    digests=False,
) -> dict:
    """Sends files and folders, a short text, and a pipe: a name and an open, unbuffered file.
    `about` holds the labels it greets with, and is empty when nobody may know who this is (§4.1).

    It never raises for what the other peer did. The result holds how each item ended, as far as
    this side knows (§6.8): `items`, `cancelled`, and where they apply `declined` and `error`.

    `code`, from `code.parse`, proves to the other peer that this one was invited (§11.2). It then
    greets without `about`, and the result holds the `number` that both devices show. That is an
    experiment without an outside review of its cryptography: only a person turns it on.

    One attempt. After a cut, the same `delivery` goes on where the receiver stopped. `resumed`
    holds the bytes of each item that the receiver had already. With `digests`, the receiver can
    also repair what it has of a file, up to `bao.MOST` bytes, group by group (§7.4).
    """
    items, sources = await asyncio.to_thread(gather, paths, text, pipe)
    if digests:
        await asyncio.to_thread(add_digests, items, sources)
    offer = {
        "type": "offer", "transfer_id": secrets.token_hex(16),
        "delivery_id": delivery or secrets.token_hex(16), "items": items,
    }  # fmt: skip
    sending = Sending(peer, offer, sources, retry=delivery is not None)
    conn = others = None
    closing = frames.DONE
    try:
        if code:
            sending.code, about = code, {}
            sending.w = await asyncio.to_thread(
                pake.password, capability.X_SHORT_CODE, code.text
            )
        reachable = await links.reachable(link, route.POLICIES[peer.route_policy])
        conn = await peer._connect(reachable, frames.ALPN)
        sending.conn, sending.control = conn, Control(await conn.open_bi())
        others = asyncio.create_task(refuse_others(conn))
        await sending.greet(link, about)
        await sending.run()
        await sending.control.finish()
    except Malformed as e:
        closing, sending.error = frames.PROTOCOL_ERROR, f"broken protocol: {e}"
    except Declined as e:
        sending.declined = e.reason
    except (Unsupported, ValueError) as e:
        sending.error = str(e)
    except (Lost, iroh.IrohError):
        sending.error = "connection_lost"
    finally:
        if others:
            others.cancel()
        if sending.control:
            sending.control.drop()
        if conn:
            conn.close(closing, b"")
    return sending.report()


def gather(paths, text, pipe) -> tuple[list[dict], dict]:
    """The items to offer, and behind each id what opens its content."""
    items, files = shared.collect(paths) if paths else ([], {})
    offered = {i["id"]: i for i in items}

    def opener(file, item):
        def open_it():
            f = open(file, "rb")
            try:
                shared.still_there(file)
                stat = os.fstat(f.fileno())
                if (stat.st_size, shared.modified_ms(stat)) != (item["size"], item["modified_ms"]):
                    raise OSError("the file changed")
            except OSError:
                f.close()
                raise
            return f

        return open_it

    sources = {id: opener(file, offered[id]) for id, file in files.items()}
    if text is not None:  # v2 has no text item (§6.1)
        data = text.encode()
        items.append({"id": "text", "kind": "file", "path": "message.txt", "size": len(data)})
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
                item["blake3"] = blake3(f.read()).hexdigest()


class Sending:
    def __init__(self, peer, offer, sources, retry):
        self.peer, self.offer, self.sources, self.retry = peer, offer, sources, retry
        self.transfer = offer["transfer_id"]
        self.conn = self.control = self.declined = self.error = None
        self.code = self.w = self.number = None
        self.whole = {}  # each accepted item, and whether it was sent to its end
        self.results = {}
        self.cancelled = False
        self.moved = 0  # changes whenever something leaves
        self.resumed = {}
        self.ranged = {}  # each item that goes in ranges, and how many are asked for and not sent
        self.trees = {}  # the outboard of each of these
        self.jobs = set()

    async def greet(self, link, about):
        ours = hello.ours(about, self.peer.route_policy)
        if self.code:
            ours = meet.greeting(ours)
        await self.control.say(ours)
        theirs = await self.control.hear(frames.FIRST_MESSAGE)
        if theirs["type"] == "decline" and "transfer_id" not in theirs:
            raise Declined(theirs["reason"])
        if theirs["type"] != "hello":
            raise Malformed("no hello")
        self.negotiated = Negotiated(self.conn.remote_id().to_bytes().hex(), ours, theirs)
        routes = self.negotiated.routes
        if not await route.reached(self.conn, route.CONTROL_PATH, routes.control_on):
            raise Unsupported(NO_ROUTE)
        if self.code:
            self.negotiated.require(capability.X_SHORT_CODE)
            them, codes = self.negotiated.peer_id, self.peer.codes
            self.number = await meet.join(
                self.control, codes, self.peer.id, them, self.code, self.w
            )
        if link.token:
            # An offer without its proof would be another request (§4.4).
            self.negotiated.require("token")
        if not await route.reached(self.conn, route.PAYLOAD_PATH, routes.payload_on):
            raise Unsupported(NO_ROUTE)
        self.limits = self.negotiated.limits
        self.control.greeted(self.negotiated)
        items = self.offer["items"]
        if over_a_cap(items, self.limits):
            raise Declined("too_large")
        if len(items) > self.limits["max_items_per_page"]:
            raise ValueError("more files than one transfer can list: send fewer at once")
        # The longest answer has to fit too.
        worst = [{"id": i["id"], "status": "failed", "reason": "hash_mismatch"} for i in items]
        worst = {"type": "complete", "transfer_id": self.transfer, "items": worst}
        frames.encode(worst, self.control.limits)

    async def run(self):
        await self.control.say(self.offer)
        who, answer = await race(
            answer=self._answer(),
            user_cancelled=self.peer.cancelled.wait(),
            timeout=asyncio.sleep(frames.ANSWER),
        )
        if who != "answer":
            await self._withdraw(who)
        elif answer["type"] == "accept":
            await self._stream(answer)

    async def _next(self) -> dict:
        while True:
            message = await self.control.hear()
            if message.get("transfer_id") != self.transfer:
                raise Malformed("another transfer")
            if message["type"] != "progress":  # only advice
                return message

    async def _answer(self) -> dict:
        message = await self._next()
        match message["type"]:
            case "accept":
                answers.check_accept(message, self.offer)
                # A folder is over as soon as it is accepted.
                folders = {i["id"] for i in self.offer["items"] if i["kind"] == "dir"}
                self.whole = {i["id"]: i["id"] in folders for i in message["items"]}
            case "complete":
                self._completed(message)
            case "decline":
                raise Declined(message["reason"])
            case _:
                raise Malformed("not an answer")
        return message

    def _completed(self, message):
        answers.check_complete(message, self.offer)
        self.results = {i["id"]: i for i in message["items"]}

    async def _word(self) -> bool:
        """The receiver's next word after `accept`: True for its results, False for a cancel,
        which they follow."""
        while (message := await self._next())["type"] == "range_request":
            self._more_ranges(message)
        if message["type"] == "complete":
            self._completed(message)
        elif message["type"] != "cancel":
            raise Malformed("not expected during a transfer")
        return message["type"] == "complete"

    def _more_ranges(self, message):
        id = message["item_id"]
        if id not in self.ranged:
            raise Malformed("ranges of an item that was not accepted with ranges")
        item = next(i for i in self.offer["items"] if i["id"] == id)
        answers.check_ranges(message["ranges"], item)
        if not self.cancelled:
            self._send_ranges(item, message["ranges"])

    def _send_ranges(self, item, ranges):
        open_ = self.ranged[item["id"]] = self.ranged.get(item["id"], 0) + len(ranges)
        if open_ > 2 * bao.MAX_RANGES:
            raise Malformed("too many ranges at once")
        for range_ in ranges:
            self._start(self._send_range(item, range_))

    def _start(self, work):
        job = asyncio.create_task(work)
        self.jobs.add(job)
        job.add_done_callback(self.jobs.discard)

    async def _say_cancel(self, reason):
        await self.control.say({"type": "cancel", "transfer_id": self.transfer, "reason": reason})

    async def _withdraw(self, reason):
        """Takes the offer back before it was answered (§6.7, rule 4)."""
        self.cancelled = reason == "user_cancelled"
        if not self.cancelled:
            self.error = reason
        with suppress(TimeoutError, Lost, Declined):
            await self._say_cancel(reason)
            async with asyncio.timeout(1):
                answer = await self._answer()
            if answer["type"] == "accept":
                # They crossed. No stream is opened, and the receiver says how each item ended.
                self.cancelled = True
                async with asyncio.timeout(frames.LAST_WORD):
                    while not await self._word():
                        pass

    async def _stream(self, accept):
        """Sends the accepted files until the receiver says how they ended."""
        items = {i["id"]: i for i in self.offer["items"]}
        self.gate = asyncio.Semaphore(self.limits["max_concurrent_streams"])
        for want in accept["items"]:
            if "ranges" in want:
                self._send_ranges(items[want["id"]], want["ranges"])
            elif not self.whole[want["id"]]:
                self._start(self._send_file(items[want["id"]], want))

        async def end_jobs():
            jobs = list(self.jobs)
            for job in jobs:
                job.cancel()
            await asyncio.gather(*jobs, return_exceptions=True)

        deadline = None
        try:
            while True:
                if deadline:
                    waits = {"late": asyncio.sleep(max(0, deadline - time.monotonic()))}
                else:
                    waits = {
                        "no_route": route.lost(self.conn, self.negotiated.routes.payload_on),
                        "stopped": self.peer.cancelled.wait(),
                        "late": stands_still(lambda: self.moved, frames.NO_CHANGE),
                    }
                who, over = await race(word=self._word(), **waits)
                if who == "no_route":
                    self.error = NO_ROUTE
                    return
                if who == "late":
                    self.error = "timeout"
                if who == "late" or over is True and who == "word":
                    return
                if not deadline:
                    self.cancelled, deadline = True, time.monotonic() + frames.LAST_WORD
                    await end_jobs()
                    if who == "stopped":
                        await self._say_cancel("user_cancelled")
        finally:
            await end_jobs()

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

    async def _send_range(self, item, range_):
        """One range, with the hash pairs that prove it (§7.5)."""
        async with self.gate:
            stream = None
            try:
                stream = await self.conn.open_uni()
                header = Header(self.transfer, item["id"], *bao.span(range_, item["size"]), 1)
                await stream.write_all(header.encode())
                try:
                    outboard = await self._outboard(item)
                    with await in_thread(self.sources[item["id"]]) as f:
                        walk = bao.Walk(bytes.fromhex(item["blake3"]), item["size"], range_)
                        while part := walk.next():
                            kind, at, length = part
                            if kind == "pair":
                                data = outboard[at : at + length]
                            else:
                                f.seek(at)
                                data = f.read(length)
                            if not await in_thread(walk.take, data):
                                raise OSError("the file changed")
                            if not walk.next():
                                # The receiver may have had the rest already.
                                self.whole[item["id"]] = True
                            await stream.write_all(data)
                            self.moved += 1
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

    async def _send_file(self, item, want):
        async with self.gate:
            stream = source = None
            try:
                stream = await self.conn.open_uni()
                offset, hasher, failed = want.get("offset", 0), blake3(), None
                try:
                    source = await in_thread(self.sources[item["id"]])
                    if offset and not await in_thread(
                        starts_with, source, offset, want["prefix_blake3"], hasher
                    ):
                        offset, hasher = 0, blake3()
                        source.seek(0)
                except OSError as e:
                    offset, failed = 0, e
                self.resumed[item["id"]] = offset
                # Sent also when that failed: the receiver learns from a short stream which file
                # it will not get (§7.6).
                left = item["size"] - offset if "size" in item else None
                header = Header(self.transfer, item["id"], offset, left)
                await stream.write_all(header.encode())
                try:
                    if failed:
                        raise failed
                    digest = await self._send_body(stream, source, hasher, left)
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
                # Closing a pipe would wait for a read that hangs.
                if source and item.get("seekable", True):
                    source.close()

    async def _send_body(self, stream, source, hasher, size) -> bytes:
        sent = 0
        while data := await in_thread(source.read, rules.CHUNK):
            sent += len(data)
            if size is not None and sent > size:
                raise OSError("the file grew")
            hasher.update(data)
            await stream.write_all(data)
            self.moved += 1
        if size is not None and sent != size:
            raise OSError("the file got shorter")
        return hasher.digest()

    def report(self) -> dict:
        def end(item):
            if not self.whole and not self.results:  # no answer, or a no
                return {"status": "cancelled" if self.cancelled else "not_delivered"}
            whole, result = self.whole.get(item["id"]), self.results.get(item["id"])
            return answers.claim(item, whole, result, self.cancelled, self.retry)

        items = [{"id": i["id"], "path": i["path"], **end(i)} for i in self.offer["items"]]
        out = {"delivery_id": self.offer["delivery_id"], "items": items, "cancelled": self.cancelled}
        more = {"resumed": {k: v for k, v in self.resumed.items() if v}}
        more |= {"declined": self.declined, "error": self.error, "number": self.number}
        return out | {k: v for k, v in more.items() if v}


def starts_with(source, length, digest, hasher) -> bool:
    """Whether the first `length` bytes have this digest. `hasher` has read them then."""
    while length and (data := source.read(min(length, rules.CHUNK))):
        hasher.update(data)
        length -= len(data)
    return not length and hasher.hexdigest() == digest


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
