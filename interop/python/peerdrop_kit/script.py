"""Plays the conversations of scenarios.json and scenarios-v2.json. The script plays the other peer,
and may break the rules. `Run` has this implementation as the peer under test, in this process.
`remote.AdapterRun` puts any other program in its place."""

import asyncio
import io
import json
import os
import re
import secrets
import shutil
import struct
import time
import weakref
from contextlib import AsyncExitStack, suppress
from pathlib import Path

from blake3 import blake3
from iroh import iroh_ffi as iroh
from peerdrop_py import rules
from peerdrop_py.peer import AskPerson, Declined, Lost, Peer
from peerdrop_py.v2 import bao, pull
from peerdrop_py.v2 import frames as v2
from peerdrop_py.v2 import send as v2_send
from peerdrop_py.v2 import token as v2_token
from peerdrop_py.v2.data import Header
from peerdrop_py.v2.session import Control

PROJECT = Path(__file__).resolve().parents[1]
FOLDER = Path(os.environ.get("PEERDROP_FIXTURES") or PROJECT / "../../docs/protocol/fixtures")
SCENARIOS, SCENARIOS_V2 = (
    json.loads((FOLDER / f"{n}.json").read_text("utf-8"))["scenarios"] for n in ("scenarios", "scenarios-v2")
)
PATIENCE = 40  # seconds; a dead connection takes 30 to notice


class Mismatch(AssertionError):
    """The peer did something else than the rule wants."""

    def __init__(self, what, expected, actual):
        super().__init__(f"{what}: expected {expected!r}, got {actual!r}")
        self.what, self.expected, self.actual = what, expected, actual


class Unheard(Mismatch):
    """The connection went away without the peer's close code: lost in the network, or never sent."""


def same(what, want, got):
    if got != want:
        raise Mismatch(what, want, got)


def content(value) -> bytes:
    if "text" in value:
        return value["text"].encode()
    if "hex" in value:
        return bytes.fromhex(value["hex"])
    return bytes((i * 7 + i // 251) % 256 for i in range(value["pattern"]))


async def wait_for(what, want, now, enough=None):
    """Until `now()` is `want`, or `enough` takes it."""
    enough = enough or (lambda got: got == want)
    end = time.monotonic() + PATIENCE
    while True:
        try:
            got = now()
        except (PermissionError, FileNotFoundError) as error:
            # A directory entry can appear before Windows lets us read it, or move during a scan.
            got = type(error).__name__
        else:
            if enough(got):
                return
        if time.monotonic() >= end:
            raise Mismatch(f"{what} within {PATIENCE} s", want, got)
        await asyncio.sleep(0.02)


def on_the_lan(endpoint) -> list[str]:
    """Where a `local_only` script is: on this PC, so its loopback address. From one of its other
    addresses, this PC may pick the address of its VPN as the source, which is not local (§9.1)."""
    return loopback(endpoint.addr().direct_addresses())


def loopback(addrs) -> list[str]:
    """The same ports on this PC's loopback addresses. A port of IPv6 stays one of IPv6: another program
    may have that number on 127.0.0.1, and a dial fails when it answers (#469)."""
    return sorted({("[::1]:" if a[0] == "[" else "127.0.0.1:") + a.rpartition(":")[2] for a in addrs})


def shown(stream: bytes | bytearray) -> str:
    """A data stream in hex, without the middle of a long one."""
    text = stream.hex()
    short = text if len(text) < 400 else f"{text[:200]}...{text[-128:]}"
    return f"{len(stream)} bytes: {short}"


class IrohDriver:
    """Private boundary for a local Run. Streams keep the endpoint's ordered read/write interface."""

    name = "iroh"

    async def peer(self, home, listen):
        return await Peer.open(home, listen)

    async def bind(self, alpn, relay):
        mode = iroh.RelayMode.disabled()
        if relay:
            # Only a meeting place. The test relay has no QUIC address discovery.
            relays = iroh.RelayMap.empty()
            relays.insert(iroh.RelayConfig(url=relay))
            mode = iroh.RelayMode.custom(relays)
        endpoint = await iroh.Endpoint.bind(
            iroh.EndpointOptions(
                preset=iroh.preset_minimal(),
                relay_mode=mode,
                secret_key=secrets.token_bytes(32),
                # Avoid advertising this PC's VPN as a local path (§9.1).
                bind_addr="0.0.0.0:0" if relay else "127.0.0.1:0",
                alpns=[alpn],
            )
        )
        if relay:
            try:
                await endpoint.online()
            except BaseException:
                await endpoint.close()
                raise
        return endpoint

    def addresses(self, endpoint):
        return on_the_lan(endpoint)

    async def accept(self, endpoint):
        return await (await (await endpoint.accept_next()).accept()).connect()

    async def connect(self, endpoint, remote, alpn):
        addr = iroh.EndpointAddr(remote.id(), None, self.addresses(remote))
        return await endpoint.connect(addr, alpn)


class Connection:
    """The script's side of one connection."""

    def __init__(self, peer_id, conn, bi):
        self.peer_id, self.conn = peer_id, conn
        self.number = Control(bi).number  # of this control stream
        self.send, self.recv = bi.send(), bi.recv()
        self.end = None  # EOF and transport interruption both end a script read
        self.challenge = None
        self.accepted = None  # the latest `accept` it was given
        self.kept = []  # messages that were heard, and are for the next step
        self.open = []
        self.streams = []  # an open stream ends when nothing refers to it any more

    async def say(self, message):
        payload = json.dumps(message).encode()
        await self.send.write_all(struct.pack(">I", len(payload)) + payload)

    async def hear(self) -> dict | None:
        """The next message as it was sent, or None at the end."""
        if self.kept:
            return self.kept.pop()
        try:
            async with asyncio.timeout(PATIENCE):
                header = await self.recv.read(4)
                if not header:
                    self.end = "eof"
                    return None
                header += await rules.read_exact(self.recv.read, 4 - len(header))
                (length,) = struct.unpack(">I", header)
                message = json.loads(await rules.read_exact(self.recv.read, length))
        except EOFError:
            raise Mismatch("the control frame", "complete", "truncated") from None
        except (iroh.IrohError, ConnectionResetError):
            self.end = "interrupted"  # the broken step checks the actual reset code
            return None
        self.challenge = message.get("challenge", self.challenge)
        if message["type"] == "accept":
            self.accepted = message
        return message


class Run:
    peer: Peer  # from `start_peer` on
    relay = None  # the URL of one that both use, for a peer that has no other way

    def __init__(self, scenario, folder, v2, *, driver=None):
        self.driver = driver or IrohDriver()
        self.v2 = v2
        self.role, self.steps = scenario["role"], scenario["steps"]
        self.expires = scenario.get("name") == "a_sender_that_tells_nothing_new_gets_none"
        self.setup = scenario["setup"]
        self.folder, self.inbox, self.home = folder, folder / "inbox", folder / "home"
        self.names = {}  # what "$name" stands for
        self.tokens = {}
        self.endpoints, self.connections = {}, {}
        self.offered = set()  # the peers that made an offer
        self.pipelining = set()  # transfer_ids that already sent a later page (§6.5)
        self.times_asked, self.yes = 0, asyncio.Event()
        self.person = scenario["setup"].get("person", "yes")
        self.serving = self.work = None

    # --- The peer under test ---

    async def start_peer(self):
        self.peer = await self.driver.peer(self.home, self.role == "acceptor")
        self.peer.attempts = 1
        self.peer.max_bytes = self.setup.get("max_bytes")
        # Sessions keep this callback. A bound method would keep the script's streams alive too.
        owner = weakref.ref(self)

        async def ask(offer):
            run = owner()
            return await run.ask(offer) if run is not None else False

        self.peer.ask = ask
        if self.setup.get("unknown_peers") != "refuse":
            self.peer.inbox = self.inbox
        if self.role == "acceptor":
            self.serving = asyncio.create_task(self.peer.serve())

    async def stop_peer(self):
        """Like a crash: no task gets to write down how it ended."""
        tasks = [t for t in (self.serving, self.work, *self.peer.serving) if t]
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        await self.peer.endpoint.close()

    async def ask(self, offer):
        self.times_asked += 1
        if self.person == "waits":
            await self.yes.wait()
        if "takes" in self.setup and self.person != "no":
            return {i["id"] for i in offer["items"] if i["path"] in self.setup["takes"]}
        return self.person != "no"

    async def make_tokens(self):
        for number, (name, token) in enumerate(self.setup.get("tokens", {}).items()):
            if self.role == "initiator":
                self.tokens[name] = rules.new_token()
                continue
            target, text = self.inbox / token["target"], None
            if token["grant"] == "pull":
                share = self.setup["share"][token["target"]]
                ((file, value),) = share["files"].items()
                target, text = self.folder / file, share.get("text")
                target.write_bytes(content(value))
            self.tokens[name] = await self.issue(token, target, text, number)

    async def issue(self, token, target, text, number) -> str:
        # Each has a time of its own, because `issue` returns the same token for the same wish.
        expires = time.time() - 1 if token.get("expired") else time.time() + 3600 + number
        link = self.peer.issue(token["grant"], target, text, token.get("max_uses"), expires)
        return link.token

    async def revoke(self, token):
        self.peer.revoke(rules.token_id(rules.token_secret(token)))

    def tested(self, connection) -> str:
        """The id of the peer under test."""
        return self.peer.id

    def found(self) -> dict:
        files = (p for p in self.inbox.rglob("*") if p.is_file())
        out = {p.relative_to(self.inbox).as_posix(): p for p in files}
        return {k: p.read_bytes() for k, p in out.items() if rules.PARTIALS not in k}

    def parts(self) -> list:
        return list(self.inbox.rglob(f"{rules.PARTIALS}/*"))

    def unfinished(self) -> int:
        total = 0
        for part in self.parts():
            with suppress(FileNotFoundError):
                total += part.stat().st_size
        return total

    # --- The script ---

    async def endpoint(self, letter):
        if letter not in self.endpoints:
            self.endpoints[letter] = await self.driver.bind(self.alpn(), self.relay)
        return self.endpoints[letter]

    def alpn(self):
        return v2.ALPN if self.v2 else rules.ALPN

    async def id_of(self, letter) -> str:
        return (await self.endpoint(letter)).id().to_bytes().hex()

    async def proof(self, connection, want, me) -> dict:
        """The right `auth`, or as wrong as `want` says."""
        issuer, holder = self.tested(connection), me
        if self.role == "initiator":
            issuer, holder = holder, issuer
        if "holder" in want:
            holder = await self.id_of(want["holder"])
        if want.get("swapped"):
            issuer, holder = holder, issuer
        challenge = want.get("challenge", connection.challenge)
        challenge = self.names.get(str(challenge)[1:], challenge)
        secret = rules.token_secret(self.tokens[want["token"]])
        if self.v2:
            direction = want.get("direction", "initiator_to_acceptor")
            transfer = await self.value(want["transfer_id"], "a")
            number = want["stream"] if "stream" in want else await connection.number()
            fields = (direction, want["operation"], number, transfer)
            mac = want.get("mac") or v2_token.mac(secret, challenge, issuer, holder, *fields)
            return {"token_id": v2_token.token_id(secret), "mac": mac}
        mac = rules.token_mac(secret, challenge, issuer, holder, want["operation"])
        return {"token_id": rules.token_id(secret), "mac": mac}

    async def value(self, v, on):
        """What a value of `say` stands for."""
        if isinstance(v, str) and v.startswith("$"):
            return self.names[v[1:]]
        if isinstance(v, list):
            return [await self.value(i, on) for i in v]
        if not isinstance(v, dict):
            return v
        if "$digest_of" in v:
            length = await self.value(v["length"], on)
            return blake3(content(v["$digest_of"])[:length]).hexdigest()
        if "$prove" in v or "$proof" in v:
            want = v.get("$prove") or v["$proof"]
            return await self.proof(self.connections[on], want, await self.id_of(on[0]))
        return {k: await self.value(i, on) for k, i in v.items()}

    async def check(self, want, got, on, at="message"):
        if want == "*":
            if got is None:
                raise Mismatch(at, "any value", got)
        elif isinstance(want, str) and want.startswith("$"):
            if got is None:
                raise Mismatch(at, "any value", got)
            same(at, self.names.setdefault(want[1:], got), got)
        elif isinstance(want, list) and want and isinstance(want[0], dict):
            if not isinstance(got, list) or len(got) != len(want):
                raise Mismatch(at, want, got)
            for item in want:
                id = self.names.get(item["id"][1:], item["id"])
                if id.startswith("$"):  # not met yet, so what it holds must tell
                    keys = {k: item[k] for k in ("path", "text") if k in item}
                else:
                    keys = {"id": id}
                alike = [g for g in got if keys.items() <= g.items()]
                if len(alike) != 1:
                    raise Mismatch(f"{at}, one item with {keys}", want, got)
                await self.check(item, alike[0], on, f"{at} with {keys}")
        elif isinstance(want, dict) and not any(k.startswith("$") for k in want):
            if not isinstance(got, dict):
                raise Mismatch(at, want, got)
            for key, field in want.items():
                await self.check(field, got.get(key), on, f"{at}.{key}")
        else:
            same(at, await self.value(want, on), got)

    async def hear(self, on, type=None):
        """The next message. `progress` may come at any time, so it only counts for a step that
        wants it."""
        message = await self.hear_any(on)
        while message and message["type"] == "progress" != type:
            message = await self.hear_any(on)
        return message

    async def hear_any(self, on):
        message = await self.connections[on].hear()
        if self.folder.name in json.dumps(message):
            raise Mismatch("what a message tells", "no path of this device", message)
        return message

    async def stream(self, on, s):
        connection = self.connections[on]
        if "hex" in s:
            stream = await connection.conn.open_uni()
            connection.streams.append(stream)
            with suppress(iroh.IrohError):  # the receiver may stop it
                await stream.write_all(bytes.fromhex(s["hex"]))
                await stream.finish()
            return
        data = content(s["content"])
        offset = await self.value(s.get("offset", 0), on)
        length = s.get("body_len", len(data) - offset)
        length = rules.UNKNOWN_LENGTH if length == "unknown" else length
        transfer = await self.value(s["transfer_id"], on)
        item = await self.value(s["item"], on)
        out = bytearray(self.header(transfer, item, offset, length))
        out[4] = s.get("mode" if self.v2 else "flags", 0)
        out += data[offset:][: s.get("send")]
        if "send" not in s:
            out += bytes(32) if s.get("trailer") == "wrong" else blake3(data).digest()
        try:
            stream = await connection.conn.open_uni()
        except iroh.IrohError:
            # At 80 s the receiver may have closed. The next step still checks not_received.
            if self.expires and s.get("offset") == "$offset" and connection.conn.close_reason() == "closed by peer: 0":
                return
            raise
        connection.streams.append(stream)
        with suppress(iroh.IrohError):  # the receiver may stop it
            if not s.get("before_header"):
                await stream.write_all(bytes(out))
            match s.get("end", "finish"):
                case "finish":
                    await stream.finish()
                case "reset":
                    await stream.reset(0)
                case "open":
                    connection.open.append(stream)

    def header(self, transfer, item, offset, length) -> bytes:
        if not self.v2:
            return rules.data_header(transfer, item, offset, length)
        length = None if length == rules.UNKNOWN_LENGTH else length
        return Header(transfer, item, offset, length).encode()

    def range_stream(self, transfer, item, data, range_) -> bytes:
        size = len(data)
        root, outboard = bao.outboard(io.BytesIO(data).read, size)
        out = bytearray(Header(transfer, item, *bao.span(range_, size), 1).encode())
        walk = bao.Walk(root, size, range_)
        while part := walk.next():
            kind, at, length = part
            out += (outboard if kind == "pair" else data)[at : at + length]
            walk.take(bytes(out[-length:]) if length else b"")
        return bytes(out)

    async def send_ranges(self, on, s):
        """Sends every range of an item that it is asked for, until it hears of something else.
        `change` breaks the one that holds a group; with `hold`, that one stays open and nothing
        follows it."""
        connection, data = self.connections[on], content(s["content"])
        transfer, change = await self.value(s["transfer_id"], on), s.get("change", {})
        times = change.get("times", 0)
        asked = next(i for i in connection.accepted["items"] if i["id"] == s["item"])["ranges"]
        while True:
            for start, end in asked:
                out = bytearray(self.range_stream(transfer, s["item"], data, (start, end)))
                broken = times and start <= change["group"] < end
                if broken:
                    times -= 1
                    if change.get("flip"):
                        out[-1] ^= 1
                    del out[len(out) - change.get("cut", 0) :]
                    out += bytes.fromhex(change.get("add_hex", ""))
                stream = await connection.conn.open_uni()
                connection.streams.append(stream)
                with suppress(iroh.IrohError):  # the receiver may stop it
                    await stream.write_all(bytes(out))
                    if broken and change.get("hold"):
                        connection.open.append(stream)
                        return
                    await stream.finish()
            if not (heard := await self.hear(on)):
                raise Mismatch("the word after the ranges", "a message", "the end")
            if heard["type"] == "range_request":
                got = heard["transfer_id"], heard["item_id"]
                if got != (transfer, s["item"]):
                    raise Mismatch("what a range_request is for", [transfer, s["item"]], list(got))
                asked = heard["ranges"]
            elif heard["type"] == "progress":
                asked = []
            else:
                connection.kept.append(heard)  # for the next step
                return

    async def coming(self, on):
        async with asyncio.timeout(PATIENCE):
            return await self.connections[on].conn.accept_uni()

    async def receive(self, on, s):
        data, got = content(s["content"]), bytearray()
        stream = await self.coming(on)
        async with asyncio.timeout(PATIENCE):
            while part := await stream.read(rules.CHUNK):
                got += part
        ids = (await self.value(s["transfer_id"], on), await self.value(s["item"], on))

        def whole(offset):
            unknown = s.get("body_len") == "unknown"
            length = rules.UNKNOWN_LENGTH if unknown else len(data) - offset
            return self.header(*ids, offset, length) + data[offset:] + blake3(data).digest()

        if "range" in s:
            want = self.range_stream(*ids, data, s["range"])
            if s.get("short"):
                header = Header(*ids, *bao.span(s["range"], len(data)), 1).encode()
                if not got.startswith(header) or len(got) >= len(want):
                    raise Mismatch("a range cut short", f"{header.hex()}, then too little", shown(got))
            elif got != want:
                raise Mismatch("a range", shown(want), shown(got))
        elif s.get("short"):  # ended, not reset, and the receiver can tell
            start = self.header(*ids, 0, len(data))
            if not got.startswith(start) or len(got) >= len(whole(0)):
                raise Mismatch("a stream cut short", f"{start.hex()}, then too little", shown(got))
        elif got != whole(s.get("offset", 0)) and not (s.get("or_whole") and got == whole(0)):
            raise Mismatch("the data stream", shown(whole(s.get("offset", 0))), shown(got))

    async def start(self, on, s):
        endpoint = await self.endpoint(on[0])
        mode = "pull" if s.get("fetch") else "push"
        addrs = self.driver.addresses(endpoint)
        token = rules.new_token() if s.get("token") is True else self.tokens.get(s.get("token"))
        link = rules.Link(await self.id_of(on[0]), mode, [], addrs, token)
        if self.v2:
            about = {} if s.get("labels", True) else {"about": {}}
            paths = [self.folder / name for name in s.get("send", ())]
            pipe = next(((k, io.BytesIO(content(v))) for k, v in s.get("pipe", {}).items()), None)
            if s.get("fetch"):
                work = pull.fetch(self.peer, link, self.inbox, s.get("delivery"))
            else:
                about |= {"digests": s.get("digests", False), "delivery": s.get("delivery")}
                work = v2_send.push(self.peer, link, paths, pipe=pipe, **about)
        elif s.get("fetch"):
            work = self.peer.fetch(link, self.inbox, s.get("delivery"))
        else:
            paths = [self.folder / name for name in s["send"]]
            work = self.peer.push(link, paths, delivery=s.get("delivery"))
        self.work = asyncio.create_task(work)
        conn = await self.driver.accept(endpoint)
        self.connections[on] = Connection(on[0], conn, await conn.accept_bi())

    async def report(self, want):
        assert self.work, "after `start`"
        out: dict
        try:
            async with asyncio.timeout(PATIENCE):
                out = await self.work
        except Declined as e:
            out = {"declined": e.reason}
        except (Lost, AskPerson, EOFError) as e:
            out = {"reason": repr(e)}
        self.work = None
        if not want:
            return
        ends = {
            i["path"]: i["status"] + (f":{i['reason']}" if i["status"] == "failed" else "")
            for i in out.get("items", ())
        }
        same("how each item ended", want.get("items", {}), ends)
        same("declined", want.get("declined"), out.get("declined"))
        same("another delivery", want.get("other_delivery", False), out.get("error") == pull.OTHER)
        same("cancelled", want.get("cancelled", False), out.get("cancelled", False))

    async def why_closed(self, on) -> str:
        with suppress(TimeoutError):
            async with asyncio.timeout(2):
                return await self.connections[on].conn.closed()
        return "of the control stream, with the connection still open"

    @staticmethod
    async def stopped(stream, code):
        async with asyncio.timeout(PATIENCE):
            same("the code a stream was stopped with", code, await stream.stopped())

    async def step(self, step):
        on = step.get("on", "a")
        # Only `connect` and `operation` run before there is one.
        connection: Connection = self.connections.get(on)  # ty: ignore[invalid-assignment]
        ((kind, arg),) = [(k, v) for k, v in step.items() if k != "on"]
        match kind:
            case "connect":
                conn = await self.driver.connect(await self.endpoint(on[0]), self.peer.endpoint, self.alpn())
                self.connections[on] = Connection(on[0], conn, await conn.open_bi())
            case "operation":  # another control stream of `a`, for `a/1`
                first = self.connections[on.split("/")[0]]
                async with asyncio.timeout(PATIENCE):
                    bi = await (first.conn.open_bi() if arg == "opens" else first.conn.accept_bi())
                self.connections[on] = Connection(on[0], first.conn, bi)
                self.connections[on].challenge = first.challenge
            case "start":
                await self.start(on, arg)
            case "say":
                message = await self.value(arg, on)
                if message.get("type") == "offer":
                    self.offered.add(on[0])
                await connection.say(message)
            case "hear":
                message = await self.hear(on, arg["type"])
                # An attempt may outlive its connection for a moment, so its sender asks again (§3.7).
                # To any other peer, "active" is a leak.
                end = time.monotonic() + 20
                while (
                    message
                    and message.get("state") == "active" != arg.get("state")
                    and on[0] in self.offered
                    and time.monotonic() < end
                ):
                    await asyncio.sleep(0.5)  # a peer may limit the messages on one stream
                    delivery = message["delivery_id"]
                    await connection.say({"type": "delivery_check", "delivery_id": delivery})
                    message = await self.hear(on)
                if not message:
                    raise Mismatch("message", arg, f"the end: {await self.why_closed(on)}")
                if arg.get("type") not in (None, "*", message["type"]):
                    raise Mismatch("message", arg, message)
                if message["type"] == "offer" and message.get("page_index"):
                    self.pipelining.add(message.get("transfer_id"))
                await self.check(arg, message, on)
            case "closed" if arg is not True:
                message = await self.hear(on)
                while (
                    arg == 1
                    and message
                    and message["type"] == "offer"
                    and message.get("page_index")
                    and message.get("transfer_id") in self.pipelining
                ):
                    message = await self.hear(on)
                if message:
                    want = f"the end, with code {arg}, and no message before it"
                    raise Mismatch("the connection", want, message)
                async with asyncio.timeout(PATIENCE):
                    reason = await connection.conn.closed()
                # "closed by peer: 0", or with a reason "closed by peer: why (code 0)"
                code = re.search(r"(\d+)\)?$", reason)
                if not code:
                    raise Unheard("the close code", str(arg), reason)
                same("the close code", str(arg), code[1])
            case "closed":
                if message := await self.hear(on):
                    raise Mismatch("the control stream", "its end, and no message before it", message)
            case "broken":
                if message := await self.hear(on):
                    raise Mismatch("the control stream", f"a reset with code {arg}", message)
                async with asyncio.timeout(PATIENCE):
                    same("the code of the reset", arg, await connection.recv.received_reset())
            case "raw":
                await connection.send.write_all(bytes.fromhex(arg))
            case "second":
                bi = await connection.conn.open_bi()
                await bi.send().write_all(b"\0")
                await self.stopped(bi.send(), arg)
            case "stopped":
                await self.stopped(connection.open.pop(), arg)
            case "stop":
                await (await self.coming(on)).stop(arg)
            case "change":
                for name, value in arg.items():
                    (self.folder / name).write_bytes(content(value))
            case "refused":
                message = await self.hear(on)
                if message and message["type"] not in ("decline", "cancel"):
                    raise Mismatch("message", "the end, a decline or a cancel", message)
            case "stream":
                await self.stream(on, arg)
            case "receive":
                await self.receive(on, arg)
            case "send_ranges":
                await self.send_ranges(on, arg)
            case "reset":
                for stream in connection.open:
                    await stream.reset(0)
                connection.open.clear()
            case "finish":
                await connection.send.finish()
            case "hang_up":
                connection.conn.close(0, b"")
            case "files":
                want = {k: content(v) for k, v in arg.items()}
                await wait_for("the files in the inbox", want, self.found)
            case "has_file":
                want = {k: content(v) for k, v in arg.items()}
                await wait_for("files in the inbox", want, self.found, lambda now: want.items() <= now.items())
            case "file_count":
                await wait_for("the number of files", arg, lambda: len(self.found()))
            case "asked":
                await wait_for("questions to the person", arg, lambda: self.times_asked, lambda now: now >= arg)
                same("questions to the person", arg, self.times_asked)
            case "unfinished":
                if arg:
                    await wait_for("unfinished bytes", arg, self.unfinished, lambda now: now >= arg)
                else:
                    await wait_for("unfinished files", 0, lambda: len(self.parts()))
            case "person":
                if isinstance(arg, dict):
                    ((does, ids),) = arg.items()
                    ids = await self.value(ids, on)
                    self.peer.pause(ids) if does == "pauses" else self.peer.cancel_items(ids)
                elif arg == "pauses":
                    self.peer.pause()
                elif arg == "yes":
                    self.person = "yes"
                    self.yes.set()
                else:
                    self.peer.cancel()
            case "revoke":
                await self.revoke(self.tokens[arg])
            case "forget":
                shutil.rmtree(self.home / "deliveries", ignore_errors=True)
            case "restart":
                await self.stop_peer()
                await self.start_peer()
            case "parts_kept":
                same("unfinished bytes after a restart", True, self.unfinished() > 0)
            case "silence":
                await asyncio.sleep(arg)
            case "report":
                await self.report(arg)
            case _:
                raise AssertionError(f"this runner has no step {kind}")

    async def run(self):
        self.inbox.mkdir()
        for name, value in self.setup.get("files", {}).items():
            (self.folder / name).write_bytes(content(value))
        await self.start_peer()
        try:
            await self.make_tokens()
            for number, step in enumerate(self.steps, 1):
                try:
                    await self.step(step)
                except Exception as e:
                    e.add_note(f"step {number}: {json.dumps(step)}")
                    raise
        finally:
            async with AsyncExitStack() as closing:
                for endpoint in self.endpoints.values():
                    closing.push_async_callback(endpoint.close)
                await self.stop_peer()


def play(scenario, tmp_path, v2):
    # A name that no message holds by chance.
    folder = tmp_path / f"local-{os.urandom(8).hex()}"
    folder.mkdir()

    async def go():
        async with asyncio.timeout(120):
            await Run(scenario, folder, v2).run()

    asyncio.run(go())
