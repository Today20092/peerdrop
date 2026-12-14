"""The receiving side: listens, asks its person, and saves what arrives."""

import asyncio
import contextlib
import errno
import json
import os
import secrets
import shutil
import threading
import time
from collections import Counter

from blake3 import blake3
from iroh import iroh_ffi as iroh

from . import link, names, route, wire
from .disk import Folder, NoMark
from .peer import HELLO_WAIT, LIMITS, WINDOW, Control, Lost, Paths, drop, hello, labels, refuse_more
from .store import fields_digest

CHUNK = 256 * 1024
IDLE = 60  # seconds without data (§3.4)
HASHING = 300  # while the sender hashes what it sends only the rest of
STUCK = 600  # no change in any item
PERSON = 300
CLOSING = 15
EARLIER = 35  # for another attempt at the same delivery, whose connection may be dead
CONNECTIONS, OF_ONE_PEER, HANDSHAKES, PROMPTS = 64, 8, 64, 8
STEP = 16 * 1024 * 1024  # room that is taken at once for a file of unknown length


class Failed(Exception):
    """An item ends as failed, with this reason."""


class Stopped(Exception):
    """The transfer stops: what reads a stream lets go of it."""


class Declined(Exception):
    pass


class Room:
    """What transfers will still write, shared by all on one drive (§9.2)."""

    _lock, _taken = threading.Lock(), Counter()

    def __init__(self, path):
        self.path, self.drive, self.left = path, os.stat(path).st_dev, 0

    def take(self, count) -> bool:
        with self._lock:
            try:
                free = shutil.disk_usage(self.path).free
            except OSError:
                free = None  # no reason to decline
            if free is not None and free - self._taken[self.drive] < count:
                return False
            self._taken[self.drive] += count
            self.left += count
            return True

    def wrote(self, count):
        """`count` bytes are on the disk now. Negative: that many were given back."""
        with self._lock:
            count = min(count, self.left)
            self._taken[self.drive] -= count
            self.left -= count

    def free(self):
        self.wrote(self.left)


class Item:
    def __init__(self, offered: dict):
        self.id, self.kind, self.path = offered["id"], offered["kind"], offered["path"]
        self.size = offered.get("size") if self.kind == "file" else None
        self.seekable = self.size is not None and offered.get("seekable") is not False
        self.modified, self.offered_digest = offered.get("modified_ms"), offered.get("blake3")
        self.fields = fields_digest(offered)
        self.parts = None  # its path as this system holds it. None: it cannot be taken
        self.wanted = self.streamed = False
        self.proves = None  # the digest of the saved file that the sender has to prove
        self.offset, self.hasher, self.part = 0, None, None
        self.result = None  # (status, reason)


class Receiver:
    """Listens with a peer. `ask(question)` gives True, False, or the ids that the person takes."""

    def __init__(self, peer, inbox, ask, strangers=True, max_bytes=None, tell=lambda event: None):
        self.peer, self.ask, self.strangers = peer, ask, strangers
        self.max_bytes, self.tell = max_bytes, tell
        self.inbox = Folder.root(inbox, create=True)
        self.store = peer.store()
        self.hidden = self._own_folder()
        self.running = {}  # (peer, delivery): an event for its end
        self.sessions, self.prompts = set(), 0
        self._clean()

    def _own_folder(self) -> Folder:
        """Where unfinished files are. Named by this peer, as two may have one inbox."""
        at = self.inbox
        for name in (names.PARTIALS, self.peer.id[:16]):
            with contextlib.suppress(FileExistsError):
                at.sub(name, create=True).close()
            at = at.sub(name)
        return at

    def _clean(self):
        """Deletes what a crash left and no delivery can use."""
        keep = self.store.parts()
        for name in self.hidden.listed():
            if name not in keep:
                with contextlib.suppress(OSError):
                    self.hidden.remove(name)

    def unfinished(self) -> list:
        """The sizes of the unfinished files."""
        out = []
        for name in self.hidden.listed():
            with contextlib.suppress(OSError), self.hidden.open(name) as file:
                out.append(os.fstat(file.fileno()).st_size)
        return out

    def forget(self):
        self.store.forget()

    def cancel(self):
        for session in self.sessions:
            if session.transfer:
                session.transfer.cancel("us")

    async def serve(self):
        """Takes connections until the endpoint closes. Strangers cannot hold it up (§9.1)."""
        greeting = {}  # task: the address that it talks to
        while incoming := await self.peer.endpoint.accept_next():
            address = await _address(incoming)
            if len(greeting) >= HANDSHAKES:
                most = Counter(greeting.values()).most_common(1)[0][0]
                next(task for task, a in greeting.items() if a == most).cancel()
            task = asyncio.create_task(self._greet(incoming))
            greeting[task] = address
            task.add_done_callback(lambda t: greeting.pop(t, None))

    async def _greet(self, incoming):
        with contextlib.suppress(iroh.IrohError, TimeoutError):
            async with asyncio.timeout(HELLO_WAIT):
                conn = await (await incoming.accept()).connect()
            session = Session(self, conn)
            self.sessions.add(session)
            session.task = asyncio.create_task(session.run())
            session.task.add_done_callback(lambda _: self.sessions.discard(session))

    def crowded(self, session) -> bool:
        same = sum(s.remote == session.remote for s in self.sessions)
        return same > OF_ONE_PEER or len(self.sessions) > CONNECTIONS


async def _address(incoming) -> str:
    """Whom a handshake counts for: an IPv4 address, or the first 64 bits of an IPv6 one."""
    with contextlib.suppress(iroh.IrohError, AttributeError):
        ip = route.ip_of((await incoming.remote_addr()).addr)
        if ip:
            return str(ip) if ip.version == 4 else ip.exploded[:19]
    return "?"


async def let_go(stream):
    """The rest of this stream is not wanted."""
    with contextlib.suppress(iroh.IrohError):
        await stream.stop(0)


class Session:
    """One connection that another peer opened."""

    def __init__(self, receiver, conn):
        self.receiver, self.conn, self.paths = receiver, conn, Paths(conn)
        self.remote = conn.remote_id().to_bytes().hex()
        self.labels, self.control, self.transfer, self.task = {}, None, None, None
        self.used, self.last = set(), None  # transfer ids
        self.streams, self.helpers = set(), []
        conn.set_receive_window(WINDOW)
        conn.set_max_concurrent_uni_streams(2 * LIMITS["max_concurrent_streams"])

    async def run(self):
        try:
            async with asyncio.timeout(HELLO_WAIT):
                self.control = Control(await self.conn.accept_bi())
            self.helpers += [
                asyncio.create_task(refuse_more(self.conn)),
                asyncio.create_task(self._take_streams()),
            ]
            await self._talk()
        except wire.Malformed as e:
            self.malformed(e)
        except (Lost, TimeoutError, iroh.IrohError):
            if self.transfer and self.transfer.state == "ended":
                await self._closed(CLOSING)
        finally:
            self.conn.close(0, b"")
            if self.transfer:
                await self.transfer.abandon()
            await drop([*self.helpers, *self.streams])

    def malformed(self, why):
        self.receiver.tell({"event": "protocol_error", "peer": self.remote, "why": str(why)})
        self.conn.close(1, b"")

    async def _closed(self, seconds):
        with contextlib.suppress(TimeoutError):
            async with asyncio.timeout(seconds):
                await self.conn.closed()

    async def _talk(self):
        first = await self.control.hear(lambda: False, HELLO_WAIT)
        if first["type"] == "probe":
            return await self._probed()
        wire.need(first["type"] == "hello", "no hello")
        self.labels = link.shown(first)
        mine = hello(self.receiver.max_bytes)  # no labels: whoever connects may be a stranger (§4.1)
        self.paths.lan_only = first["route_policy"] == "local_only"
        if self.receiver.crowded(self):
            return await self._refuse("busy")
        # Every path here is direct, so only `local_only` forbids one (§5.2).
        if not await self.paths.within(10, self.paths.allowed):
            return await self._refuse("route_policy")
        self.control.limits = wire.effective(mine["limits"], first["limits"])
        if self.paths.lan_only:
            self.helpers.append(asyncio.create_task(self.paths.keep()))
        await self.control.say("hello", **mine)
        self.expect_offer()
        while True:
            self._handle(await self.control.hear(lambda: not self.transfer))

    def expect_offer(self):
        """An offer has to come soon, or the connection closes."""
        count = len(self.used)

        def late():
            if not self.transfer and len(self.used) == count:
                self.conn.close(0, b"")

        asyncio.get_running_loop().call_later(IDLE, late)

    def _handle(self, message):
        kind, id, transfer = message["type"], message.get("transfer_id"), self.transfer
        if not transfer and kind == "offer":
            wire.need(len(message["items"]) <= self.control.limits["max_items_per_page"], "too many items")
            wire.need(id not in self.used, "a transfer_id used twice")
            self.used.add(id)
            self.last, self.transfer = id, Transfer(self, message)
            return
        # After a decline, these may still be on their way for the offer that it answered (§6.2).
        wire.need(kind in ("progress", "cancel") and id == self.last, f"{kind}, out of order")
        if transfer and kind == "cancel":
            transfer.cancel("them")
        elif transfer:
            transfer.told(message)

    async def _refuse(self, reason):
        await self.control.say("decline", reason=reason)
        await self._closed(CLOSING)

    async def _probed(self):
        if self.receiver.strangers and await self.paths.local_within(6):
            await self.control.say("profile", protocol=2, **labels(), capabilities=[])
        else:
            await self.control.say("refused", reason="not_discoverable")
        await self.control.hear(lambda: False, CLOSING)
        raise wire.Malformed("a message after a probe")

    async def _take_streams(self):
        with contextlib.suppress(iroh.IrohError):
            while True:
                task = asyncio.create_task(self._stream(await self.conn.accept_uni()))
                self.streams.add(task)
                task.add_done_callback(self.streams.discard)

    async def _stream(self, stream):
        """Reads a header, and hands the stream to the item that it is for (§7.1)."""

        async def exactly(count):
            out = b""
            while len(out) < count:
                part = await stream.read(count - len(out))
                if not part:
                    raise EOFError
                out += part
            return out

        try:
            async with asyncio.timeout(HELLO_WAIT):
                header = await wire.read_header(exactly)
        except wire.Malformed as e:
            return self.malformed(e)
        except iroh.IrohError:
            return  # reset before it said what it is. The deadline settles its item
        except TimeoutError:
            header = None
        transfer = self.transfer
        item = transfer.waits_for(header) if header and transfer else None
        await (transfer.receive(item, header, stream) if item else let_go(stream))


class Transfer:
    """One offer, from its first check to `complete`."""

    def __init__(self, session, offer):
        self.session, self.receiver, self.control = session, session.receiver, session.control
        self.store, self.id = self.receiver.store, offer["transfer_id"]
        self.delivery = offer.get("delivery_id") or self.id
        self.offer, self.items = offer, {i["id"]: Item(i) for i in offer["items"]}
        self.state, self.number, self.key = "offered", None, None
        self.cancelled, self.stop, self.change = None, asyncio.Event(), asyncio.Event()
        self.moved = self.hashed = self.sent_progress = time.monotonic()
        self.verified, self.hash_told = {}, False  # what the sender said it hashed, by item
        self.room = Room(self.receiver.inbox.path)
        self.reading = set()
        self.counted = 0  # bytes for the cap of a transfer
        self.placing, self.folders, self.taken, self.made = threading.Lock(), {}, {}, set()
        self.task = asyncio.create_task(self._work())

    # --- What the session says ---

    def cancel(self, who):
        if self.state == "offered" and who == "them":  # it is dropped, and not answered (§6.7)
            self.state = "ended"
            self.task.cancel()
            self.session.helpers.append(asyncio.create_task(self.control.finish()))
            self._close_later(2)
        elif self.state == "offered":
            self.cancelled = who
            self.change.set()
        elif self.state == "accepted" and not self.cancelled:
            self.cancelled = who
            self.stop.set()
            self.change.set()

    def told(self, progress):
        """The sender may hash before it sends the rest of a file. That gives it time (§3.4)."""
        for entry in progress.get("items") or ():
            count = entry.get("bytes_verified") or 0
            hashes = entry["phase"] == "verifying_existing" and entry["id"] in self.items
            if hashes and count > self.verified.get(entry["id"], -1):
                self.verified[entry["id"]] = count
                self.hashed, self.hash_told = time.monotonic(), True

    def waits_for(self, header):
        item = self.items.get(header.item)
        if self.state != "accepted" or self.stop.is_set() or header.transfer != self.id or header.mode:
            return None
        if not item or not item.wanted or item.kind != "file" or item.streamed or item.result:
            return None
        item.streamed = True
        return item

    async def abandon(self):
        """The connection is over. What can be used again stays."""
        self.stop.set()
        self.change.set()
        await drop([self.task])
        await self._settle_streams()
        for item in self.items.values():
            if item.part and not item.result and not item.seekable:
                await asyncio.to_thread(self._delete_part, item)
        self._over()

    def _over(self):
        self.room.free()
        if self.key:
            self.receiver.running.pop(self.key).set()
            self.key = None

    def _close_later(self, seconds):
        asyncio.get_running_loop().call_later(seconds, self.session.conn.close, 0, b"")

    # --- The work ---

    async def _work(self):
        try:
            try:
                nothing_to_send = await self._answer()
            except Declined as e:
                self._over()
                self.session.transfer = None  # before the answer goes out, as another offer may follow
                self.session.expect_offer()
                self.receiver.tell({"event": "declined", "reason": str(e), "peer": self.session.remote})
                return await self.control.say("decline", transfer_id=self.id, reason=str(e))
            if not nothing_to_send:
                await self._wait()
                await self._finish()
            await self._complete()
        except Lost:
            pass  # the session sees it too
        except Exception as e:  # a bug or a broken disk: the other side must not wait for it
            self.receiver.tell({"event": "error", "why": f"{type(e).__name__}: {e}"})
            self.session.conn.close(0, b"")

    async def _answer(self) -> bool:
        """Sends `accept`. True: there is nothing to send, so `complete` is the answer."""
        offer, limits, items = self.offer, self.control.limits, self.items.values()
        if offer.get("auth") is not None:
            raise Declined("token_invalid")  # no token was agreed on, and it is never ignored (§4.3)
        if not self.receiver.strangers or not await self.session.paths.local_within(6):
            raise Declined("unauthorized")
        if names.contradiction((i.path, i.kind) for i in items):
            raise Declined("manifest_invalid")
        root = self.receiver.inbox.path
        for item in items:
            if item.kind in ("file", "dir") and names.is_safe(item.path, limits["max_path_bytes"]):
                item.parts = names.fitting(item.path, root, item.kind == "dir")
        await self._alone()
        self.number, known = self.store.find(self.session.remote, self.delivery)
        if known:
            await asyncio.to_thread(self._compare, known)
        rest = [i for i in items if i.parts and not i.result and not i.proves]
        proofs = [i for i in items if i.proves]
        if not rest and not proofs:
            if any(i.result for i in items):
                return True
            raise Declined("unsupported")
        self._check_caps(rest)
        if rest:
            taken = await self._ask(rest)
            if not taken and not proofs:
                raise Declined("user_declined")
            rest = [i for i in rest if i.id in taken]
        await self._look_at_parts(rest)
        if not self.room.take(sum((i.size or 0) - i.offset for i in rest)):
            raise Declined("storage_full")
        for item in (*rest, *proofs):
            item.wanted = True
        entries = []
        for item in items:
            if item.wanted:
                entry = {"id": item.id}
                if item.offset:
                    entry["offset"] = item.offset
                    entry["prefix_blake3"] = item.proves or item.hasher.hexdigest()
                entries.append(entry)
        frame = wire.encode({"type": "accept", "transfer_id": self.id, "items": entries})
        if len(frame) - 4 > limits["max_list_bytes"]:
            raise Declined("too_large")
        states = {i.id: "wanted" for i in rest}
        begin = (self.store.begin, self.session.remote, self.delivery, offer["items"], states)
        self.number = await asyncio.to_thread(*begin)
        self.counted = sum(i.size or 0 for i in rest)
        self.state, self.moved = "accepted", time.monotonic()
        await self.control.say("accept", transfer_id=self.id, items=entries)
        return False

    async def _alone(self):
        """One attempt at a delivery runs at a time (§9.4)."""
        key, running = (self.session.remote, self.delivery), self.receiver.running
        try:
            async with asyncio.timeout(EARLIER):
                while key in running:
                    await running[key].wait()
        except TimeoutError:
            raise Declined("busy") from None
        running[key], self.key = asyncio.Event(), key

    def _compare(self, known):
        """What a retry offers against what its delivery was (§9.4)."""
        for item in self.items.values():
            row = known.get(item.id)
            if not row or row["fields"] != item.fields:
                raise Declined("delivery_conflict")
            if row["state"] == "publishing":
                self._after_a_crash(item, row)
            saved = row["state"] == "saved"
            digests = {item.offered_digest, row["offered"], row["blake3"] if saved else None} - {None}
            if len(digests) > 1:
                raise Declined("delivery_conflict")
            if not saved:
                if row["part"] and row["inbox"] == self.receiver.inbox.path and item.seekable:
                    item.part = row["part"]
            elif item.kind == "dir" or item.size == 0 or item.offered_digest:
                item.result = ("saved", None)
            elif item.seekable and row["blake3"]:
                item.proves, item.offset = row["blake3"], item.size
            else:
                raise Declined("delivery_conflict")

    def _after_a_crash(self, item, row):
        """The file was about to get its name. Only if it is there, whole, was it saved (§9.3)."""
        row["state"] = "wanted"
        if row["part"] in self.receiver.hidden.listed() or row["inbox"] != self.receiver.inbox.path:
            return
        row["part"] = None
        *folders, name = json.loads(row["place"])
        with contextlib.suppress(OSError), contextlib.ExitStack() as opened:
            at = self.receiver.inbox
            for part in folders:
                at = opened.enter_context(at.sub(part))
            file = opened.enter_context(at.open(name))
            if _hash(file, blake3()).hexdigest() == row["blake3"]:
                row["state"] = "saved"
                self.store.set(row["number"], item.id, state="saved", part=None, place=None, inbox=None)

    def _check_caps(self, rest):
        limits, sizes = self.control.limits, [i.size or 0 for i in rest]
        file, whole = limits["max_file_bytes"], limits["max_transfer_bytes"]
        if file is not None and max(sizes, default=0) > file or whole is not None and sum(sizes) > whole:
            raise Declined("too_large")
        # Without pages, every result has to fit one frame. Better no transfer than one without results.
        worst = len('{"type":"complete","transfer_id":"","items":[]}') + len(self.id)
        worst += sum(len('{"id":"","status":"failed","reason":"hash_mismatch"},') + len(i) for i in self.items)
        if worst > limits["max_list_bytes"]:
            raise Declined("too_large")

    async def _ask(self, rest) -> set:
        receiver = self.receiver
        if receiver.prompts >= PROMPTS and not self.number:
            raise Declined("busy")
        receiver.prompts += 1
        question = {
            "peer": self.session.remote,
            "labels": self.session.labels,
            "items": [{"id": i.id, "path": i.path, "kind": i.kind, "size": i.size} for i in rest],
            "left_out": [i.path for i in self.items.values() if not i.parts],
        }
        asking = asyncio.ensure_future(receiver.ask(question))
        gone = asyncio.create_task(self.change.wait())
        try:
            await asyncio.wait({asking, gone}, timeout=PERSON, return_when=asyncio.FIRST_COMPLETED)
            answer = asking.result() if asking.done() and not self.cancelled else False  # no answer is a no
        finally:
            receiver.prompts -= 1
            await drop([asking, gone])
        ids = {i.id for i in rest}
        return ids if answer is True else ids & set(answer or ())

    async def _look_at_parts(self, rest):
        """Hashes what is kept of each file now, not what was once written (§7.2)."""
        for item in rest:
            if not item.part:
                continue
            try:
                with self.receiver.hidden.open(item.part) as file:
                    if not 0 < os.fstat(file.fileno()).st_size <= item.size:
                        raise OSError
                    item.hasher = blake3()
                    while data := await asyncio.to_thread(file.read, 8 * CHUNK):
                        await asyncio.to_thread(item.hasher.update, data)
                        item.offset += len(data)
                        await self._tell_hashing(item)
            except OSError:
                await asyncio.to_thread(self._delete_part, item)
                item.offset, item.hasher = 0, None

    async def _tell_hashing(self, item):
        if time.monotonic() - self.sent_progress >= 1:
            self.sent_progress, done = time.monotonic(), item.offset
            entry = {"id": item.id, "phase": "verifying_existing", "bytes_done": done, "bytes_verified": done}
            await self.control.say("progress", transfer_id=self.id, items=[entry])

    async def _wait(self):
        """Until every file has a result, the transfer is cancelled, or a deadline is over."""
        files = [i for i in self.items.values() if i.wanted and i.kind == "file"]
        while not self.cancelled and any(not i.result for i in files):
            self.change.clear()
            with contextlib.suppress(TimeoutError):
                async with asyncio.timeout(1):
                    await self.change.wait()
            now, hashing = time.monotonic(), any(i.offset and not i.streamed and not i.result for i in files)
            quiet = now - self.moved
            if hashing and quiet < STUCK:
                quiet = min(quiet, now - self.hashed) if self.hash_told else quiet - HASHING + IDLE
            if quiet >= IDLE:
                break
        self.stop.set()
        if self.cancelled == "us":
            await self.control.say("cancel", transfer_id=self.id, reason="user_cancelled")
        await self._settle_streams()
        end = ("cancelled", None) if self.cancelled else ("failed", "not_received")
        for item in files:
            if not item.result:
                await self._settle(item, *end)

    async def _settle_streams(self):
        """A file that gets its name just now keeps it. Every other stream lets go at once."""
        if self.reading:
            await asyncio.gather(*self.reading, return_exceptions=True)

    async def _finish(self):
        for item in self.items.values():
            if item.kind == "dir" and item.wanted:
                made = None if self.cancelled else await asyncio.to_thread(self._make_folder, item)
                await self._settle(item, *(made or ("cancelled", None)))
        await asyncio.to_thread(self._folder_times)

    async def _complete(self):
        results = []
        for item in self.items.values():
            status, reason = item.result or ("skipped", None)
            results.append({"id": item.id, "status": status, **({"reason": reason} if reason else {})})
        self.state = "ended"
        self._over()
        await self.control.say("complete", transfer_id=self.id, items=results)
        self._close_later(CLOSING)  # the sender closes; this is only for one that does not
        ends = {i.path: ":".join(filter(None, i.result or ("skipped",))) for i in self.items.values()}
        told = {"event": "received", "peer": self.session.remote, "cancelled": bool(self.cancelled)}
        self.receiver.tell({**told, "items": ends})

    async def _settle(self, item, status, reason=None):
        """Stores a result, and only then counts it (§9.3)."""
        stays = reason == "not_received" and item.seekable
        if item.part and status != "saved" and not stays:
            await asyncio.to_thread(self._delete_part, item)
        if not item.proves and not (status == "saved" and item.kind == "file"):  # `_publish` stored that
            await asyncio.to_thread(self.store.set, self.number, item.id, state=status)
        item.result = (status, reason)
        self.moved = time.monotonic()
        self.change.set()

    # --- Data streams ---

    async def receive(self, item, header, stream):
        task = asyncio.current_task()
        self.reading.add(task)
        self.moved = time.monotonic()
        try:
            try:
                await self._take(item, header, stream)
                result = ("saved", None)
            except Failed as e:
                result = ("failed", str(e))
                await let_go(stream)
            except iroh.IrohError:
                # A reset can overtake the `cancel` that explains it (§7.6).
                with contextlib.suppress(TimeoutError):
                    async with asyncio.timeout(1):
                        await self.stop.wait()
                if self.stop.is_set():
                    return
                result = ("failed", "not_received")
            except Stopped:
                raise
            except Exception as e:  # a bug must not leave the item without a result
                self.receiver.tell({"event": "error", "why": f"{type(e).__name__}: {e}"})
                result = ("failed", "not_saved")
                await let_go(stream)
            await self._settle(item, *result)
        except Stopped:
            await let_go(stream)
        finally:
            self.reading.discard(task)

    async def _read(self, stream) -> bytes:
        reading = asyncio.ensure_future(stream.read(CHUNK))
        stop = asyncio.ensure_future(self.stop.wait())
        await asyncio.wait({reading, stop}, return_when=asyncio.FIRST_COMPLETED)
        if self.stop.is_set():
            await drop([reading, stop])
            raise Stopped
        stop.cancel()
        self.moved = time.monotonic()
        return reading.result()

    async def _take(self, item, header, stream):
        """Reads one stream in mode 0 to its end, and checks all that §7.3 lists."""
        known = item.size is not None
        length = item.size - header.offset if known else None
        if header.offset not in (0, item.offset) or header.length != length:
            raise Failed("not_received")
        hasher = item.hasher if header.offset and not item.proves else blake3()
        file = None
        try:
            if not item.proves:
                file = await asyncio.to_thread(self._open_part, item, header.offset)
            left, tail = length, b""
            while data := await self._read(stream):
                if known:
                    body, tail = data[:left], tail + data[left:]
                    left -= len(body)
                    if len(tail) > 32:
                        raise Failed("not_received")
                else:
                    data = tail + data  # the last 32 bytes may be the digest
                    body, tail = data[:-32], data[-32:]
                    self._count_unknown(item, len(body))
                if body:
                    await asyncio.to_thread(self._write, file, hasher, body)
            if left or len(tail) != 32:
                raise Failed("not_received")
            digest = hasher.hexdigest()
            if item.proves:
                # A proof without bytes is only the digest, which has to be that of the saved file.
                if tail.hex() != item.proves or not header.offset and digest != item.proves:
                    raise Failed("hash_mismatch")
                return
            if tail.hex() != digest or item.offered_digest not in (None, digest):
                raise Failed("hash_mismatch")
            await asyncio.to_thread(self._publish, item, file, digest)
        finally:
            if file:
                file.close()

    def _count_unknown(self, item, count):
        """A length that nobody knew is counted before its bytes are kept."""
        limits = self.control.limits
        item.offset += count
        self.counted += count
        file, whole = limits["max_file_bytes"], limits["max_transfer_bytes"]
        if file is not None and item.offset > file or whole is not None and self.counted > whole:
            raise Failed("too_large")
        if self.room.left < count and not self.room.take(max(STEP, count)) and not self.room.take(count):
            raise Failed("storage_full")

    def _write(self, file, hasher, data):
        hasher.update(data)
        if file:
            view = memoryview(data)
            try:
                while view:
                    view = view[file.write(view) :]
            except OSError as e:
                raise Failed(_reason(e)) from e
            self.room.wrote(len(data))

    def _open_part(self, item, offset):
        hidden = self.receiver.hidden
        try:
            if item.part:
                file = hidden.open(item.part, write=True)
                if not offset:  # the sender starts over, and all of it needs its room again
                    file.truncate(0)
                    self.room.wrote(-item.offset)
                file.seek(offset)
                return file
            item.part = secrets.token_hex(16)
            file = hidden.create(item.part)
            if item.seekable:
                self.store.set(self.number, item.id, part=item.part, inbox=self.receiver.inbox.path)
            return file
        except OSError as e:
            raise Failed(_reason(e)) from e

    def _delete_part(self, item):
        with contextlib.suppress(OSError):
            self.receiver.hidden.remove(item.part)
        if self.number:
            self.store.set(self.number, item.id, part=None)
        item.part = None

    # --- Final names ---

    def _publish(self, item, file, digest):
        """Bytes, mark, time, flush, intention, name, result: in this order (§9.2.1, §9.3)."""
        hidden = self.receiver.hidden
        try:
            if not hidden.mark(file, item.part):
                self.receiver.tell({"event": "not_marked", "path": item.path})
            if item.modified is not None:
                hidden.set_time(item.modified, file)
            os.fsync(file.fileno())
            while not self._name(item, file, digest):
                pass  # somebody took that name in the meantime
        except NoMark as e:
            raise Failed("not_saved") from e
        except OSError as e:
            raise Failed(_reason(e)) from e
        self.store.set(self.number, item.id, state="saved", part=None, place=None, inbox=None)
        item.part = None

    def _name(self, item, file, digest) -> bool:
        with self.placing:
            folder = self._folder(item.parts[:-1])
            try:
                name = self._free_name(folder, item.parts[-1])
                plan = {"blake3": digest, "part": item.part, "inbox": self.receiver.inbox.path}
                plan["place"] = json.dumps([*folder.names, name])
                self.store.set(self.number, item.id, state="publishing", **plan)
                self._names_in(folder)[1].add(names.fold(name))
                self.receiver.hidden.move_to(file, item.part, folder, name)
                return True
            except FileExistsError:
                return False
            finally:
                if folder is not self.receiver.inbox:
                    folder.close()

    def _names_in(self, folder):
        """The names in a folder, and their folds. Read once for a transfer."""
        if folder.names not in self.taken:
            there = set(folder.listed())
            folds = {names.fold(n) for n in there} | (set() if folder.names else {names.fold(names.PARTIALS)})
            self.taken[folder.names] = (there, folds)
        return self.taken[folder.names]

    def _free_name(self, folder, wanted, is_folder=False):
        _, folds = self._names_in(folder)
        name, number = wanted, 2
        while names.fold(name) in folds:
            name, number = names.numbered(wanted, number, is_folder), number + 1
        return name

    def _folder(self, parts) -> Folder:
        """Opens the folder of an item below the inbox, and makes what is missing."""
        at = self.receiver.inbox
        for end in range(1, len(parts) + 1):
            key, following = tuple(parts[:end]), None
            if key in self.folders:
                with contextlib.suppress(OSError):
                    following = at.sub(self.folders[key])
            following = following or self._enter(at, parts[end - 1])
            self.folders[key] = following.names[-1]
            if at is not self.receiver.inbox:
                at.close()
            at = following
        return at

    def _enter(self, at, part) -> Folder:
        """A folder that has this very name, or a new one. A file or a link there is left alone (§9.2)."""
        there, folds = self._names_in(at)
        hidden = at is self.receiver.inbox and names.fold(part) == names.fold(names.PARTIALS)
        if part in there and not hidden:
            with contextlib.suppress(OSError):
                return at.sub(part)
        while True:
            name = self._free_name(at, part, is_folder=True)
            folds.add(names.fold(name))
            with contextlib.suppress(FileExistsError):
                new = at.sub(name, create=True)
                there.add(name)
                at.flush()
                self.made.add(new.names)
                return new

    def _make_folder(self, item):
        try:
            with self.placing:
                self._folder(item.parts).close()
            return ("saved", None)
        except OSError as e:
            return ("failed", _reason(e))

    def _folder_times(self):
        """Last, because every file that gets its name in a folder changes the time of it."""
        for item in sorted(self.items.values(), key=lambda i: -len(i.parts or ())):
            good = item.kind == "dir" and item.wanted and item.result == ("saved", None)
            if good and item.modified is not None:
                with contextlib.suppress(OSError), self._folder(item.parts) as folder:
                    if folder.names in self.made:
                        folder.set_time(item.modified)


def _reason(error) -> str:
    full = error.errno in (errno.ENOSPC, getattr(errno, "EDQUOT", -1))
    return "storage_full" if full or getattr(error, "winerror", 0) in (39, 112) else "not_saved"


def _hash(file, hasher):
    while data := file.read(8 * CHUNK):
        hasher.update(data)
    return hasher
