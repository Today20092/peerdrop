"""The sending side: one attempt to deliver files and folders."""

import asyncio
import contextlib
import os
import stat
import time
import uuid
from pathlib import Path

from blake3 import blake3
from iroh import iroh_ffi as iroh

from . import ALPN, names, wire
from .disk import Folder
from .peer import HELLO_WAIT, WINDOW, Control, Lost, Paths, drop, hello, labels, refuse_more

CHUNK = 256 * 1024
CONNECTING, PERSON, STUCK, STOPPING = 30, 300, 600, 15  # seconds (§3.4)


class Changed(Exception):
    """The source is not what was offered, or cannot be read."""


class Source:
    """A file or a folder to offer. `root` is the open place to start from, and `parts` the way down."""

    def __init__(self, path, kind, root=None, parts=(), about=None, pipe=None):
        self.path, self.kind, self.root, self.parts, self.pipe = path, kind, root, parts, pipe
        self.id = blake3(path.encode()).hexdigest()[:32]  # the same in every attempt (§6.1)
        self.size = about.st_size if about and kind == "file" else None
        self.changed = about.st_mtime_ns if about else None
        self.digest = None
        self.accepted = self.whole = False
        self.end = "not_delivered"

    def item(self) -> dict:
        out = {"id": self.id, "kind": self.kind, "path": self.path}
        if self.size is not None:
            out["size"] = self.size
        elif self.kind == "file":
            out["seekable"] = False
        if self.changed is not None and self.changed >= 0:
            out["modified_ms"] = self.changed // 10**6
        return out | ({"blake3": self.digest} if self.digest else {})

    def open(self):
        """The file, reached through no link, and still the one that was offered."""
        if self.pipe:
            return self.pipe
        with contextlib.ExitStack() as opened:
            at = opened.enter_context(Folder.root(self.root))
            for part in self.parts[:-1]:
                at = opened.enter_context(at.sub(part))
            file = at.open(self.parts[-1])
        try:
            self.check(file)
        except BaseException:
            file.close()
            raise
        return file

    def check(self, file):
        if not self.pipe:
            now = os.fstat(file.fileno())
            if (now.st_size, now.st_mtime_ns) != (self.size, self.changed):
                raise Changed


def sources(chosen: list, pipe=None) -> tuple:
    """What to offer for these files and folders, and what is left out: (path, why) for each."""
    out, left_out = [], []

    def add(*args, **more):
        path = args[0]
        try:
            path.encode()
        except UnicodeEncodeError:
            left_out.append((ascii(path), "its name is not Unicode"))
            return
        if names.is_safe(path):
            out.append(Source(*args, **more))
        else:
            left_out.append((ascii(path), "PeerDrop cannot carry this name"))

    def walk(folder, path, root, parts):
        entries = sorted(os.scandir(folder), key=lambda e: e.name)
        if not entries:
            add(path, "dir", about=os.stat(folder))
        for entry in entries:
            inside = f"{path}/{entry.name}"
            try:
                if entry.is_symlink() or entry.is_junction():
                    left_out.append((ascii(inside), "it is a link"))
                elif entry.is_dir():
                    walk(entry.path, inside, root, (*parts, entry.name))
                elif entry.is_file():
                    # `os.stat`, because what a folder of Windows says about a file can be old.
                    add(inside, "file", root, (*parts, entry.name), os.stat(entry.path))
                else:
                    left_out.append((ascii(inside), "it is neither a file nor a folder"))
            except OSError as e:
                left_out.append((ascii(inside), e.strerror or "it cannot be read"))

    for path, name in names.offered_names(chosen).items():
        real = os.path.realpath(path, strict=True)
        about = os.stat(real)
        if stat.S_ISDIR(about.st_mode):
            walk(real, name, real, ())
        elif stat.S_ISREG(about.st_mode):
            add(name, "file", os.path.dirname(real), (os.path.basename(real),), about)
        else:
            left_out.append((ascii(name), "it is neither a file nor a folder"))
    if pipe:
        add(pipe[0], "file", pipe=pipe[1])
    return out, left_out


def _digest(source) -> str:
    with source.open() as file:
        hasher = blake3()
        while data := file.read(8 * CHUNK):
            hasher.update(data)
        source.check(file)
        return hasher.hexdigest()


class Sending:
    """One attempt. `run` gives what the person may be told."""

    was_accepted = streams_stopped = False

    def __init__(self, peer, link, chosen, pipe=None, delivery=None, named=True, digests=False, policy="auto"):
        self.peer, self.link, self.named, self.policy = peer, link, named, policy
        self.sources, self.left_out = sources(chosen, pipe)
        self.by_id = {s.id: s for s in self.sources}
        self.id, self.digests = str(uuid.uuid7()) if hasattr(uuid, "uuid7") else uuid.uuid4().hex, digests
        self.delivery = delivery or self.id
        self.declined, self.why, self.cancelled = None, None, False
        self.conn = self.control = None
        self.state, self.moved = "new", time.monotonic()
        self.ended, self.person = asyncio.Event(), asyncio.Event()
        self.streams, self.task, self.told_at = {}, None, 0

    def cancel(self):
        """The person stops the transfer."""
        self.person.set()

    async def run(self) -> dict:
        try:
            if not self.sources:
                self.why = "there is nothing to send"
            elif self.link.mode != "push":
                self.why = "this link offers files, and this program cannot fetch"
            elif self.link.token:
                # No token can be proved here, and the link is not used without it (§4.4).
                self.why = "this link needs a token, which this program cannot prove"
            else:
                await self._connect()
        except wire.Malformed as e:
            self.why = f"the other side broke the protocol: {e}"
            self.conn.close(1, b"")
        except Lost:
            self.why = self.why or "the connection was lost"
        except iroh.IrohError as e:
            self.why = self.why or f"no connection: {e.message()}"
        except TimeoutError:
            self.why = self.why or "the other side did not answer in time"
        finally:
            self._claim()
            await drop([*self.streams.values()])
            if self.conn:
                self.conn.close(0, b"")  # if it is open still
        ends = {s.path: s.end for s in self.sources}
        return {
            "delivery": self.delivery, "items": ends, "declined": self.declined, "cancelled": self.cancelled,
            "why": self.why, "left_out": self.left_out,
        }  # fmt: skip

    def _claim(self):
        """Without a result, only what was sent whole may have arrived (§6.8)."""
        if self.state in ("accepted", "stopping"):
            for source in self.sources:
                if source.accepted and (source.whole or source.kind == "dir"):
                    source.end = "unconfirmed"
        if self.cancelled and self.state != "complete":
            for source in self.sources:
                if source.end == "not_delivered":
                    source.end = "cancelled"

    # --- Up to the offer ---

    async def _connect(self):
        if self.digests:
            for source in self.sources:
                if source.kind == "file" and not source.pipe:
                    with contextlib.suppress(OSError, Changed):
                        source.digest = await asyncio.to_thread(_digest, source)
        endpoint = self.peer.endpoint
        address = iroh.EndpointAddr(iroh.EndpointId.from_string(self.link.peer), None, list(self.link.addrs))
        async with asyncio.timeout(CONNECTING):
            self.conn = await endpoint.connect(address, ALPN)
            self.conn.set_receive_window(WINDOW)
            self.conn.set_max_concurrent_uni_streams(0)  # a sender takes no files
            self.control = Control(await self.conn.open_bi())
        helper, paths = asyncio.create_task(refuse_more(self.conn)), Paths(self.conn)
        try:
            await self._greet(paths)
        finally:
            await drop([helper])

    async def _greet(self, paths):
        mine = hello(about=labels() if self.named else None) | {"route_policy": self.policy}
        await self.control.say("hello", **mine)
        answer = await self.control.hear(lambda: False, HELLO_WAIT)
        if answer["type"] == "decline":
            self._refused(answer["reason"])
            return
        wire.need(answer["type"] == "hello", "no hello")
        limits = self.control.limits = wire.effective(mine["limits"], answer["limits"])
        paths.lan_only = answer["route_policy"] == "local_only"
        if not await paths.within(10, paths.allowed):
            self.declined, self.why = "route_policy", "the other side takes files only on its own network"
            return
        if not self._fits(limits):
            return
        offer = {"transfer_id": self.id, "delivery_id": self.delivery, "items": [s.item() for s in self.sources]}
        if len(wire.encode({"type": "offer", **offer})) - 4 > limits["max_list_bytes"]:
            self.why = "the list of files is too long for the other side: send them in several parts"
            return
        self.state, self.moved = "offered", time.monotonic()
        await self.control.say("offer", **offer)
        await self._talk(paths)

    def _fits(self, limits) -> bool:
        """The caps of both sides bind the sender before it offers anything (§4.5)."""
        sizes = [s.size or 0 for s in self.sources]
        file, whole = limits["max_file_bytes"], limits["max_transfer_bytes"]
        if file is not None and max(sizes) > file or whole is not None and sum(sizes) > whole:
            self.declined, self.why = "too_large", "this is more than the other side takes at once"
        elif len(sizes) > limits["max_items_per_page"]:
            self.why = f"the other side takes {limits['max_items_per_page']} files at once: send them in several parts"
        elif max(len(s.path.encode()) for s in self.sources) > limits["max_path_bytes"]:
            self.why = "a path is longer than the other side takes"
        return not self.why

    def _refused(self, reason):
        self.declined = reason if reason in wire.DECLINES else "internal"
        self.why = f"the other side said no: {self.declined}"

    # --- From the offer to the results ---

    async def _talk(self, paths):
        """Three things can end an attempt: a message, the person, and a clock."""
        hearing = asyncio.create_task(self._hear())
        watching = asyncio.create_task(self._watch())
        person = asyncio.create_task(self.person.wait())
        keeping = asyncio.create_task(paths.keep()) if paths.lan_only else None
        try:
            done, _ = await asyncio.wait({hearing, watching, person}, return_when=asyncio.FIRST_COMPLETED)
            if person in done and hearing not in done:
                await self._stop(hearing)
            elif hearing in done:
                hearing.result()
            else:
                self.why = "the other side did not answer in time"
                if self.state == "offered":
                    self.declined = "user_declined"  # no answer is a no (§3.4)
                await self.control.say("cancel", transfer_id=self.id, reason="timeout")
        finally:
            await drop([hearing, watching, person, keeping])

    async def _hear(self):
        while self.state != "complete" and not self.declined:
            self._handle(await self.control.hear(lambda: True))  # `complete` can come in each of these states
            if self.state == "stopping" and not self.streams_stopped:
                await self._reset_streams()

    def _handle(self, message):
        kind = message["type"]
        wire.need(message.get("transfer_id") == self.id, f"a {kind} for another transfer")
        if kind == "progress":
            for entry in message.get("items") or ():
                if entry["phase"] == "verifying_existing":
                    self.moved = time.monotonic()
        elif kind == "decline" and self.state == "offered":
            self._refused(message["reason"])
        elif kind == "accept" and (self.state == "offered" or self.state == "stopping" and not self.was_accepted):
            self._accepted(message["items"])
        elif kind == "complete" and self.state in ("offered", "accepted", "stopping"):
            self._complete(message["items"])
        elif kind == "cancel" and self.was_accepted:
            if self.state == "accepted":
                self.state, self.cancelled, self.moved = "stopping", True, time.monotonic()
        else:
            raise wire.Malformed(f"{kind}, out of order")

    def _accepted(self, entries):
        for entry in entries:
            source, offset = self.by_id.get(entry["id"]), entry.get("offset") or 0
            wire.need(source, "an accept of an item that was not offered")
            wire.need(not offset or source.size is not None and offset <= source.size, "an offset that cannot be")
        self.was_accepted = True
        for entry in entries:
            self.by_id[entry["id"]].accepted = True
        self.moved = time.monotonic()
        if self.state == "offered":
            self.state = "accepted"
            places = asyncio.Semaphore(self.control.limits["max_concurrent_streams"])
            for entry in entries:
                source = self.by_id[entry["id"]]
                if source.kind == "file":
                    self.streams[source.id] = asyncio.create_task(self._send(source, entry, places))

    def _complete(self, results):
        wire.need({r["id"] for r in results} == self.by_id.keys(), "results that are not those of the offer")
        for result in results:
            source, status, reason = self.by_id[result["id"]], result["status"], result.get("reason")
            if status not in wire.STATUSES:
                status, reason = "failed", "not_saved"
            if status == "failed":
                reason = reason if reason in wire.FAILURES else "not_saved"
                if source.pipe and reason == "hash_mismatch" and not source.whole:
                    reason = "not_received"  # this side cut it short (§7.3)
                status = f"failed:{reason}"
            source.end = status
        self.state = "complete"

    async def _watch(self):
        """Ends when nothing moved for too long."""
        while True:
            await asyncio.sleep(0.5)
            quiet = time.monotonic() - self.moved
            if quiet >= {"offered": PERSON, "stopping": STOPPING}.get(self.state, STUCK):
                return

    async def _stop(self, hearing):
        """The person cancels (§6.7). After `accept`, only `complete` says what became of the files."""
        before = not self.was_accepted
        self.cancelled, self.state = True, "stopping"
        await self.control.say("cancel", transfer_id=self.id, reason="user_cancelled")
        await self._reset_streams()
        with contextlib.suppress(TimeoutError, Lost):
            async with asyncio.timeout(1 if before else STOPPING):
                while not hearing.done() and not (before and self.was_accepted):
                    await asyncio.wait({hearing}, timeout=0.05)
            if not hearing.done():  # an `accept` crossed the `cancel`, so a `complete` follows
                async with asyncio.timeout(STOPPING):
                    await asyncio.wait({hearing})
            hearing.result()

    async def _reset_streams(self):
        self.streams_stopped = True
        await drop(list(self.streams.values()))

    # --- Data streams (§7.2, §7.6) ---

    async def _send(self, source, entry, places):
        async with places:
            stream = await self.conn.open_uni()
            try:
                await self._write(source, entry, stream)
                await stream.finish()
            except (OSError, Changed):
                # A short stream with a normal end tells the receiver which file it was for.
                with contextlib.suppress(iroh.IrohError):
                    await stream.finish()
                source.whole = False
            except iroh.IrohError:
                source.whole = False  # the receiver stopped it, or the connection is gone
            except asyncio.CancelledError:
                with contextlib.suppress(iroh.IrohError):
                    await stream.reset(0)
                raise
            self.moved = time.monotonic()

    async def _write(self, source, entry, stream):
        offset = entry.get("offset") or 0
        file, hasher = None, blake3()
        try:
            try:
                file = await asyncio.to_thread(source.open)
                if offset:
                    hasher = await self._prefix(source, file, offset)
                    if hasher.hexdigest() != entry["prefix_blake3"]:
                        offset, hasher = 0, blake3()
                        file.seek(0)
            except (OSError, Changed):
                offset = 0
                raise
            finally:
                length = None if source.pipe else source.size - offset
                await stream.write_all(wire.Header(self.id, source.id, offset, length).encode())
            left = length
            while left != 0:
                data = await asyncio.to_thread(file.read, CHUNK if left is None else min(CHUNK, left))
                if not data:
                    if left is None:
                        break
                    raise Changed
                await asyncio.to_thread(hasher.update, data)
                await stream.write_all(data)
                self.moved = time.monotonic()
                left = left if left is None else left - len(data)
            source.check(file)
            # Claimed before it goes out: from here on the receiver may have all of it.
            source.whole = True
            await stream.write_all(hasher.digest())
        finally:
            if file:
                file.close()

    async def _prefix(self, source, file, count):
        hasher, done, told = blake3(), 0, time.monotonic()
        while done < count:
            data = await asyncio.to_thread(file.read, min(8 * CHUNK, count - done))
            if not data:
                raise Changed
            await asyncio.to_thread(hasher.update, data)
            done += len(data)
            self.moved = time.monotonic()
            if self.moved - max(told, self.told_at) >= 1:  # at most 4 a second for all items (§6.6)
                told = self.told_at = self.moved
                entry = {"id": source.id, "phase": "verifying_existing", "bytes_done": 0, "bytes_verified": done}
                await self.control.say("progress", transfer_id=self.id, items=[entry])
        return hasher


def pipe_of(path):
    """A source of unknown length, from a file that is only read once. `-` is the standard input."""
    if path == "-":
        return open(0, "rb", buffering=0, closefd=False)
    return open(Path(path), "rb", buffering=0)
