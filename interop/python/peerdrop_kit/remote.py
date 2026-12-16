"""Plays a conversation with a peer in another process, which an adapter drives."""

import asyncio
import json
import shutil
import subprocess
import time
from contextlib import suppress

from iroh import iroh_ffi as iroh
from jsonschema import Draft202012Validator
from peerdrop_py import rules

from .adapter import Unsupported
from .script import FOLDER, PATIENCE, Connection, Mismatch, Run, content, loopback, on_the_lan, same, wait_for

SCHEMA = json.loads((FOLDER / "../schema/peerdrop-v2.schema.json").read_text("utf-8"))
MESSAGE = Draft202012Validator(SCHEMA)
# What an adapter can be told. A scenario that needs more is reported as unsupported.
SETUP = {"files", "unknown_peers", "person", "takes", "max_bytes", "tokens", "share"}
FORGETFUL = "it takes the retry as a new delivery, so it shows no memory of the first attempt"
START = {"send", "pipe", "token", "labels", "delivery", "fetch", "digests"}


class AdapterFailed(Exception):
    """The adapter itself broke, so nothing was learned about the peer."""


class Adapter:
    """One run of the adapter's program. `heard` gets each event."""

    # Set in `start`.
    _process: asyncio.subprocess.Process
    _stdin: asyncio.StreamWriter
    _stdout: asyncio.StreamReader
    _reading: asyncio.Task

    def __init__(self, heard):
        self._heard, self._waiting, self._next = heard, {}, 0
        self.over = asyncio.get_running_loop().create_future()

    @classmethod
    async def start(cls, command, log, heard=lambda event: None):
        self = cls(heard)
        with open(log, "ab") as errors:
            try:
                # Windows would look beside this Python first, and not in the PATH.
                program = shutil.which(command[0]) or command[0]
                process = await asyncio.create_subprocess_exec(
                    program, *command[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=errors,
                    limit=2**24,
                )  # fmt: skip
            except OSError as e:
                raise AdapterFailed(f"it does not start: {e}") from e
        assert process.stdin and process.stdout  # both are pipes
        self._process, self._stdin, self._stdout = process, process.stdin, process.stdout
        self._reading = asyncio.create_task(self._read())
        return self

    async def _read(self):
        why = "it ended"
        try:
            while line := await self._stdout.readline():
                message = json.loads(line)
                if "event" in message:
                    self._heard(message)
                else:
                    waiting = self._waiting.pop(message["id"])
                    if not waiting.done():  # nobody waits for it any more
                        waiting.set_result(message)
        except (ValueError, KeyError, TypeError, AttributeError) as e:
            why = f"it wrote a line that is no answer and no event: {line[:200]!r} ({e!r})"
        for waiting in self._waiting.values():
            if not waiting.done():
                waiting.set_exception(AdapterFailed(why))
        if not self.over.done():
            self.over.set_result(why)

    async def ask(self, op, **more) -> dict:
        if self.over.done():
            raise AdapterFailed(self.over.result())
        self._next += 1
        id, answer = self._next, asyncio.get_running_loop().create_future()
        self._waiting[id] = answer
        with suppress(ConnectionError):  # its end is seen in `_read`
            self._stdin.write(json.dumps({"id": id, "op": op, **more}).encode() + b"\n")
            await self._stdin.drain()
        try:
            async with asyncio.timeout(PATIENCE):
                answer = await answer
        except TimeoutError:
            raise AdapterFailed(f"no answer to `{op}` within {PATIENCE} s") from None
        if "unsupported" in answer:
            raise Unsupported(answer["unsupported"])
        if "result" not in answer:
            raise AdapterFailed(f"`{op}`: {answer.get('error', answer)}")
        return answer["result"]

    async def crash(self):
        """Ends the peer at once, as a crash would."""
        self._heard = lambda event: None
        with suppress(ConnectionError):
            self._stdin.write(b'{"id":0,"op":"crash"}\n')
            await self._stdin.drain()
            self._stdin.close()
        try:
            async with asyncio.timeout(10):
                await self._process.wait()
        except TimeoutError:
            self._process.kill()
            await self._process.wait()
        await self._reading


class NotHere:
    """In the place of the peer that `Run` has in its own process."""

    def __getattr__(self, name):
        raise Unsupported(f"the kit cannot tell an adapter to `{name}` yet")


class AdapterRun(Run):
    def __init__(self, command, scenario, folder, relay=None, storage="durable"):
        super().__init__(scenario, folder, v2=True)
        self.relay, self.storage = relay, storage
        self.command = command
        self.peer = NotHere()  # ty: ignore[invalid-assignment]
        self.adapter = self.ended = self.last = self.delivery = None
        self.hello = {}  # what the peer said of itself
        self.questions, self.answering, self.refused = [], set(), False
        self.deliveries, self.retry = set(), False  # what was offered, and whether it is offered again
        self.folders, self.restarted, self.flat = set(), False, False
        self.here = None  # this PC's addresses
        self.trouble = asyncio.get_running_loop().create_future()
        self.log = folder.parent / f"{folder.name}.log"

    # --- The peer under test ---

    async def start_peer(self):
        if more := self.setup.keys() - SETUP:
            raise Unsupported(f"the kit cannot set up {sorted(more)} through an adapter yet")
        self.adapter = adapter = await Adapter.start(self.command, self.log, self.heard)
        adapter.over.add_done_callback(lambda f: self.fail(AdapterFailed(f.result())))
        self.where = await adapter.ask(
            "open", side=self.role, home=str(self.home), inbox=str(self.inbox),
            strangers=self.setup.get("unknown_peers", "ask"),
            max_bytes=self.setup.get("max_bytes"), **self.by_relay(),
        )  # fmt: skip

    @property
    def running(self) -> Adapter:
        assert self.adapter, "between `start_peer` and `stop_peer`"
        return self.adapter

    def by_relay(self) -> dict:
        return {"relay": self.relay} if self.relay else {}

    async def stop_peer(self):
        for task in self.answering:
            task.cancel()
        if self.adapter:
            adapter, self.adapter = self.adapter, None
            await adapter.crash()
            for connection in self.connections.values():  # or iroh looks for a new port only after 30 s
                connection.conn.close(0, b"")

    def fail(self, error):
        if self.adapter and not self.trouble.done():
            self.trouble.set_exception(error)

    async def issue(self, token, target, text, number):
        peer = token.get("peer")
        answer = await self.running.ask(
            "grant", grant=token["grant"], target=str(target), expired=token.get("expired", False),
            max_uses=token.get("max_uses"), max_total_bytes=token.get("max_total_bytes"),
            peer=peer and await self.id_of(peer), first_peer=token.get("first_peer", False), text=text,
        )  # fmt: skip
        return answer["token"]

    async def revoke(self, token):
        await self.running.ask("revoke", token=token)

    def tested(self, connection):
        return connection.conn.remote_id().to_bytes().hex()

    def heard(self, event):
        match event["event"]:
            case "asked":
                self.times_asked += 1
                task = asyncio.create_task(self.answer(event["question"]))
                self.answering.add(task)
                task.add_done_callback(self.answering.discard)
            case "ended":
                if self.ended and not self.ended.done():
                    self.ended.set_result(event)

    async def answer(self, question):
        try:
            if self.person == "waits":
                await self.yes.wait()
            some = {"paths": self.setup["takes"]} if "takes" in self.setup else {}
            await self.running.ask("answer", question=question, accept=self.person != "no", **some)
        except (Unsupported, AdapterFailed) as e:
            self.fail(e)

    # --- The script ---

    async def hear_any(self, on):
        message = await super().hear_any(on)
        if message is not None:
            for error in MESSAGE.iter_errors(message):
                raise Mismatch(
                    f"a message at {error.json_path} breaks the schema",
                    {error.validator: error.validator_value}, error.instance,
                )  # fmt: skip
            if message["type"] == "hello":
                self.hello = message
            told = json.dumps(message)
            if any(ip in told for ip in await self.addresses()):
                raise Mismatch("what a message tells", "no address of the transport", message)
        self.last = message
        return message

    async def addresses(self) -> set[str]:
        """The addresses of this PC, where the peer runs too, but for loopback. An initiator's `open`
        names none, and the kit's own endpoints listen on loopback alone, so one on every address
        says where this PC is."""
        if self.here is None:
            options = iroh.EndpointOptions(
                preset=iroh.preset_minimal(), relay_mode=iroh.RelayMode.disabled(), bind_addr="0.0.0.0:0"
            )
            everywhere = await iroh.Endpoint.bind(options)
            self.here = everywhere.addr().direct_addresses()
            await everywhere.close()
        found = {*self.where.get("addresses", ()), *self.here}
        found |= {a for e in self.endpoints.values() for a in e.addr().direct_addresses()}
        ips = {a.rpartition(":")[0].strip("[]") for a in found}
        return {ip for ip in ips if not ip.startswith("127.") and ip not in ("", "::1")}

    async def start(self, on, s):
        if more := s.keys() - START:
            raise Unsupported(f"the kit cannot start a peer with {sorted(more)} through an adapter yet")
        endpoint = await self.endpoint(on[0])
        token = rules.new_token() if s.get("token") is True else self.tokens.get(s.get("token"))
        pipe = None
        for name, value in s.get("pipe", {}).items():
            file = self.folder / f"behind-{name}"
            file.write_bytes(content(value))
            pipe = {"name": name, "file": str(file)}
        self.ended = asyncio.get_running_loop().create_future()
        more = {} if s.get("fetch") else {
            "paths": [str(self.folder / name) for name in s["send"]], "pipe": pipe,
            "labels": s.get("labels", True), "digests": s.get("digests", False),
        }  # fmt: skip
        await self.running.ask(
            "fetch" if s.get("fetch") else "send", peer_id=await self.id_of(on[0]),
            addresses=on_the_lan(endpoint), token=token, delivery_id=s.get("delivery"), **more, **self.by_relay(),
        )  # fmt: skip
        try:
            async with asyncio.timeout(PATIENCE):
                coming = asyncio.ensure_future(endpoint.accept_next())
                await asyncio.wait({coming, self.ended}, return_when=asyncio.FIRST_COMPLETED)
                if s.get("token") is True and not coming.done():
                    coming.cancel()
                    self.refused = True  # before it dialled, which is as good (§4.4)
                    return
                conn = await (await (await coming).accept()).connect()
                self.connections[on] = Connection(on[0], conn, await conn.accept_bi())
        except TimeoutError:
            told = self.ended.result() if self.ended.done() else "nothing"
            raise Mismatch("a connection from the peer", "hello", told) from None

    async def report(self, want):
        try:
            assert self.ended, "after `start`"
            async with asyncio.timeout(PATIENCE):
                event = await self.ended
        except TimeoutError:
            raise Mismatch("what the peer tells its user", want, "nothing") from None
        if not want:
            return
        same("how each item ended, for the user", want.get("items", {}), event["items"])
        # An adapter leaves out what its peer does not tell.
        for key, default in (("declined", None), ("cancelled", False), ("other_delivery", False)):
            if key in event:
                same(f"{key}, for the user", want.get(key, default), event[key])

    async def step(self, step):
        on = step.get("on", "a")
        ((kind, arg),) = [(k, v) for k, v in step.items() if k != "on"]
        if self.refused and kind != "report":
            return
        match kind:
            case "connect":
                peer, lan = self.where["peer_id"], self.where.get("addresses", ())
                lan = loopback(lan)
                addr = iroh.EndpointAddr(iroh.EndpointId.from_string(peer), self.relay, lan)
                async with asyncio.timeout(PATIENCE):
                    conn = await (await self.endpoint(on[0])).connect(addr, self.alpn())
                self.connections[on] = Connection(on[0], conn, await conn.open_bi())
            case "person" if arg != "yes":
                what = arg if isinstance(arg, dict) else {arg: None}
                ((does, ids),) = what.items()
                op, ids = does.removesuffix("s"), await self.value(ids, on)
                await self.running.ask(op, delivery_id=self.delivery, item_ids=ids)
            case "unfinished" if self.storage == "handed_off" and arg:
                pass  # it keeps no parts, and the rest of the check still counts
            case "unfinished":
                await self.unfinished_now(arg)
            case "forget":
                await self.running.ask("forget")
            case "no_experiments":
                found = [c for c in self.hello["capabilities"] if c.startswith("x-")]
                same("experiments that nobody turned on", [], found)
            case "fits_storage" if self.storage == "handed_off":
                found = [c for c in self.hello["capabilities"] if c in ("pause", "bao_ranges")]
                same("capabilities that need parts of files to be kept", [], found)
            case "fits_storage":
                pass  # what a peer with storage announces, `parts_kept` shows
            case "parts_kept":
                promised = sorted({"pause", "bao_ranges"} & {*self.hello["capabilities"]})
                if self.storage == "durable" and promised:
                    got = (await self.running.ask("unfinished"))["bytes"]
                    if not got:
                        raise Mismatch(f"what {promised} promise (§4.3)", "a kept part", got)
            case "settled":
                while self.last and self.last["type"] not in ("complete", "decline"):
                    await self.hear(on)
            case "goes_on":
                await self.goes_on(on, arg)
            case "kept_apart":
                await self.kept_apart(on, arg)
            case _:
                if kind == "say" and arg.get("type") == "offer":
                    self.delivery = arg.get("delivery_id", arg.get("transfer_id"))
                    self.retry = arg.get("delivery_id") in self.deliveries
                    self.folders |= {i["id"] for i in arg.get("items", ()) if i.get("kind") == "dir"}
                    if "delivery_id" in arg:
                        self.deliveries.add(arg["delivery_id"])
                self.restarted |= kind == "restart"
                self.flat = kind in ("files", "has_file") and self.storage == "handed_off"
                if self.flat:
                    step = {kind: {path.rpartition("/")[2]: data for path, data in arg.items()}}
                try:
                    await super().step(step)
                except Mismatch:
                    got = self.last or {}
                    if (
                        kind == "hear"
                        and self.retry
                        and got.get("type") == "accept"
                        and not any(i.get("offset") for i in got["items"])
                    ):
                        raise Unsupported(FORGETFUL) from None
                    if kind == "hear" and self.restarted and self.storage == "handed_off" and self.forgot(arg, got):
                        raise Unsupported(FORGETFUL) from None
                    if '"paused"' in json.dumps(arg) and "pause" not in self.hello["capabilities"]:
                        raise Unsupported("the peer does not announce pause") from None
                    wants = [i.get("ranges") for i in arg.get("items") or ()] if kind == "hear" else []
                    if "*" in wants and not any(i.get("ranges") for i in got.get("items", ())):
                        raise Unsupported("it asks for the whole file, as it may (§7.4)") from None
                    raise

    def found(self):
        found = super().found()
        # Downloads go into one folder, so only the last part of a path is left.
        return {name.rpartition("/")[2]: data for name, data in found.items()} if self.flat else found

    @staticmethod
    def forgot(want, got):
        """Whether `got` is what a peer says that knows nothing of an earlier attempt."""
        if want.get("type") != got.get("type"):
            return False
        if got["type"] == "delivery_status":
            return got["state"] == "unknown"
        return got["type"] == "manifest_ack" and got["next_item"] < want["next_item"]

    async def check(self, want, got, on, at="message"):
        if self.storage == "handed_off" and isinstance(want, dict) and isinstance(got, dict):
            # There is no download of an empty folder, so a peer may leave it out.
            if got.get("id") in self.folders and (want.get("status"), got.get("status")) == ("received", "skipped"):
                want = {**want, "status": "skipped"}
        await super().check(want, got, on, at)

    async def unfinished_now(self, want):
        what, end = "bytes" if want else "files", time.monotonic() + PATIENCE
        while True:
            got = (await self.running.ask("unfinished"))[what]
            if got >= want if want else got == 0:
                return
            if time.monotonic() >= end:
                raise Mismatch(f"unfinished {what} within {PATIENCE} s", want, got)
            await asyncio.sleep(0.05)

    async def goes_on(self, on, s):
        """Answers an `accept` after a crash, whether or not the peer kept a part."""
        accept = await self.hear(on)
        await self.check({"type": "accept", "transfer_id": s["transfer_id"]}, accept, on)
        (entry,) = accept["items"]
        if entry.get("ranges"):
            ids = {"transfer_id": s["transfer_id"], "item": entry["id"]}
            return await self.send_ranges(on, {**ids, "content": s["content"]})
        if not entry.get("offset"):
            raise Unsupported(FORGETFUL)
        want = await self.value({"$digest_of": s["content"], "length": entry["offset"]}, on)
        same("prefix_blake3 of the part it kept", want, entry.get("prefix_blake3"))
        await self.stream(on, {**s, "item": entry["id"], "offset": entry["offset"]})

    async def kept_apart(self, on, s):
        """Two names for one place: each file that is called saved is there with its own bytes (§6.3)."""
        transfer = s["transfer_id"]
        accept = await self.hear(on)
        await self.check({"type": "accept", "transfer_id": transfer}, accept, on)
        for item in accept["items"]:
            await self.stream(on, {"transfer_id": transfer, "item": item["id"], "content": s["contents"][item["id"]]})
        complete = await self.hear(on)
        await self.check({"type": "complete", "transfer_id": transfer}, complete, on)
        good = [i["id"] for i in complete["items"] if i["status"] in ("saved", "received")]
        if not good:
            raise Mismatch("what was saved of two good files", "one or both", complete)
        want = sorted(content(s["contents"][id]) for id in good)
        await wait_for("the bytes of the saved files", want, lambda: sorted(self.found().values()))

    async def run(self):
        work = asyncio.create_task(super().run())
        try:
            await asyncio.wait({work, self.trouble}, return_when=asyncio.FIRST_COMPLETED)
            if not work.done():
                self.trouble.result()
            work.result()
        finally:
            work.cancel()
            await asyncio.gather(work, return_exceptions=True)
            await self.stop_peer()  # if it failed to open
            self.trouble.cancel()
            if self.trouble.done() and not self.trouble.cancelled():
                self.trouble.exception()  # what the step met says more
