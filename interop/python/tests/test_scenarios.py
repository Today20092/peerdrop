"""Every conversation of scenarios.json and scenarios-v2.json. The script plays the other peer, and may break the rules."""

import asyncio
import io
import json
import os
import re
import secrets
import shutil
import struct
import time
from contextlib import suppress

import pytest
from blake3 import blake3
from iroh import iroh_ffi as iroh
from peerdrop_py import rules
from peerdrop_py.peer import AskPerson, Declined, Lost, Peer
from peerdrop_py.v2 import bao, route
from peerdrop_py.v2 import frames as v2
from peerdrop_py.v2 import send as v2_send
from peerdrop_py.v2.data import Header
from test_fixtures import FOLDER

SCENARIOS, SCENARIOS_V2 = (
    json.loads((FOLDER / f"{n}.json").read_text("utf-8"))["scenarios"]
    for n in ("scenarios", "scenarios-v2")
)
PATIENCE = 40  # seconds; a dead connection takes 30 to notice


def content(value) -> bytes:
    if "text" in value:
        return value["text"].encode()
    if "hex" in value:
        return bytes.fromhex(value["hex"])
    return bytes((i * 7 + i // 251) % 256 for i in range(value["pattern"]))


async def wait_for(what, ready):
    end = time.monotonic() + PATIENCE
    while not ready():
        assert time.monotonic() < end, f"this never came: {what}"
        await asyncio.sleep(0.02)


def on_the_lan(endpoint) -> list[str]:
    """Where a `local_only` script is, and not its VPN address."""
    addrs = endpoint.addr().direct_addresses()
    return [a for a in addrs if route.kind(a, True) == "lan_direct"]


class Connection:
    """The script's side of one connection."""

    def __init__(self, peer_id, conn, bi):
        self.peer_id, self.conn = peer_id, conn
        self.send, self.recv = bi.send(), bi.recv()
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
                (length,) = struct.unpack(">I", await rules.read_exact(self.recv.read, 4))
                message = json.loads(await rules.read_exact(self.recv.read, length))
        except (EOFError, iroh.IrohError):
            return None
        self.challenge = message.get("challenge", self.challenge)
        if message["type"] == "accept":
            self.accepted = message
        return message


class Run:
    def __init__(self, scenario, folder, v2):
        self.v2 = v2
        self.role, self.steps = scenario["role"], scenario["steps"]
        self.setup = scenario["setup"]
        self.folder, self.inbox, self.home = folder, folder / "inbox", folder / "home"
        self.names = {}  # what "$name" stands for
        self.tokens = {}
        self.endpoints, self.connections = {}, {}
        self.offered = set()  # the peers that made an offer
        self.times_asked, self.yes = 0, asyncio.Event()
        self.person = scenario["setup"].get("person", "yes")
        self.peer = self.serving = self.work = None

    # --- The peer under test ---

    async def start_peer(self):
        self.peer = await Peer.open(self.home, self.role == "acceptor")
        self.peer.attempts = 1
        self.peer.max_bytes = self.setup.get("max_bytes")
        self.peer.ask = self.ask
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

    def make_tokens(self):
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
            # Each has a time of its own, because `issue` returns the same token for the same wish.
            expires = time.time() - 1 if token.get("expired") else time.time() + 3600 + number
            link = self.peer.issue(token["grant"], target, text, token.get("max_uses"), expires)
            self.tokens[name] = link.token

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
            self.endpoints[letter] = await iroh.Endpoint.bind(
                iroh.EndpointOptions(
                    preset=iroh.preset_minimal(),
                    relay_mode=iroh.RelayMode.disabled(),
                    secret_key=secrets.token_bytes(32),
                    bind_addr="0.0.0.0:0",
                    alpns=[self.alpn()],
                )
            )
        return self.endpoints[letter]

    def alpn(self):
        return v2.ALPN if self.v2 else rules.ALPN

    async def id_of(self, letter) -> str:
        return (await self.endpoint(letter)).id().to_bytes().hex()

    async def proof(self, connection, want, me) -> dict:
        """The right `auth`, or as wrong as `want` says."""
        issuer, holder = self.peer.id, me
        if self.role == "initiator":
            issuer, holder = me, self.peer.id
        if "holder" in want:
            holder = await self.id_of(want["holder"])
        if want.get("swapped"):
            issuer, holder = holder, issuer
        challenge = want.get("challenge", connection.challenge)
        challenge = self.names.get(str(challenge)[1:], challenge)
        secret = rules.token_secret(self.tokens[want["token"]])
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

    async def check(self, want, got, on):
        if want == "*":
            assert got is not None
        elif isinstance(want, str) and want.startswith("$"):
            assert got is not None and self.names.setdefault(want[1:], got) == got
        elif isinstance(want, list) and want and isinstance(want[0], dict):
            assert isinstance(got, list) and len(got) == len(want)
            for item in want:
                id = self.names.get(item["id"][1:], item["id"])
                if id.startswith("$"):  # not met yet, so what it holds must tell
                    keys = {k: item[k] for k in ("path", "text") if k in item}
                else:
                    keys = {"id": id}
                same = [g for g in got if keys.items() <= g.items()]
                assert len(same) == 1, f"not one item with {keys}"
                await self.check(item, same[0], on)
        elif isinstance(want, dict) and not any(k.startswith("$") for k in want):
            assert isinstance(got, dict)
            for key, field in want.items():
                await self.check(field, got.get(key), on)
        else:
            assert got == await self.value(want, on)

    async def hear(self, on):
        message = await self.connections[on].hear()
        assert self.folder.name not in json.dumps(message), "a local path in a message"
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
        stream = await connection.conn.open_uni()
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
            walk.take(out[-length:] if length else b"")
        return bytes(out)

    async def send_ranges(self, on, s):
        """Sends every range of an item that it is asked for, until it hears of something else.
        `change` breaks the one that holds a group."""
        connection, data = self.connections[on], content(s["content"])
        transfer, change = await self.value(s["transfer_id"], on), s.get("change", {})
        times = change.get("times", 0)
        asked = next(i for i in connection.accepted["items"] if i["id"] == s["item"])["ranges"]
        while True:
            for start, end in asked:
                out = bytearray(self.range_stream(transfer, s["item"], data, (start, end)))
                if times and start <= change["group"] < end:
                    times -= 1
                    if change.get("flip"):
                        out[-1] ^= 1
                    del out[len(out) - change.get("cut", 0) :]
                    out += bytes.fromhex(change.get("add_hex", ""))
                stream = await connection.conn.open_uni()
                connection.streams.append(stream)
                with suppress(iroh.IrohError):  # the receiver may stop it
                    await stream.write_all(bytes(out))
                    await stream.finish()
            heard = await self.hear(on)
            if heard["type"] == "range_request":
                assert (heard["transfer_id"], heard["item_id"]) == (transfer, s["item"])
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
        ids = [await self.value(s[k], on) for k in ("transfer_id", "item")]

        def whole(offset):
            unknown = s.get("body_len") == "unknown"
            length = rules.UNKNOWN_LENGTH if unknown else len(data) - offset
            return self.header(*ids, offset, length) + data[offset:] + blake3(data).digest()

        if "range" in s:
            want = self.range_stream(*ids, data, s["range"])
            if s.get("short"):
                header = Header(*ids, *bao.span(s["range"], len(data)), 1).encode()
                assert got.startswith(header) and len(got) < len(want)
            else:
                assert got == want
        elif s.get("short"):  # ended, not reset, and the receiver can tell
            start = self.header(*ids, 0, len(data))
            assert got.startswith(start) and len(got) < len(whole(0))
        elif not (s.get("or_whole") and got == whole(0)):
            assert got == whole(s.get("offset", 0))

    async def start(self, on, s):
        endpoint = await self.endpoint(on[0])
        mode = "pull" if s.get("fetch") else "push"
        addrs = on_the_lan(endpoint)
        token = rules.new_token() if s.get("token") is True else self.tokens.get(s.get("token"))
        link = rules.Link(await self.id_of(on[0]), mode, [], addrs, token)
        if self.v2:
            about = {} if s.get("labels", True) else {"about": {}}
            paths = [self.folder / name for name in s["send"]]
            pipe = next(((k, io.BytesIO(content(v))) for k, v in s.get("pipe", {}).items()), None)
            about["digests"] = s.get("digests", False)
            work = v2_send.push(self.peer, link, paths, pipe=pipe, **about)
        elif s.get("fetch"):
            work = self.peer.fetch(link, self.inbox, s.get("delivery"))
        else:
            paths = [self.folder / name for name in s["send"]]
            work = self.peer.push(link, paths, delivery=s.get("delivery"))
        self.work = asyncio.create_task(work)
        conn = await (await (await endpoint.accept_next()).accept()).connect()
        self.connections[on] = Connection(on[0], conn, await conn.accept_bi())

    async def report(self, want):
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
        assert ends == want.get("items", {})
        assert out.get("declined") == want.get("declined"), out
        assert out.get("cancelled", False) == want.get("cancelled", False)

    @staticmethod
    async def stopped(stream, code):
        async with asyncio.timeout(PATIENCE):
            assert await stream.stopped() == code

    async def step(self, step):
        on = step.get("on", "a")
        connection = self.connections.get(on)
        ((kind, arg),) = [(k, v) for k, v in step.items() if k != "on"]
        match kind:
            case "connect":
                addr = on_the_lan(self.peer.endpoint)
                addr = iroh.EndpointAddr(self.peer.endpoint.id(), None, addr)
                conn = await (await self.endpoint(on[0])).connect(addr, self.alpn())
                self.connections[on] = Connection(on[0], conn, await conn.open_bi())
            case "start":
                await self.start(on, arg)
            case "say":
                message = await self.value(arg, on)
                if message["type"] == "offer":
                    self.offered.add(on[0])
                await connection.say(message)
            case "hear":
                message = await self.hear(on)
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
                assert message, "the end came instead of a message"
                await self.check(arg, message, on)
            case "closed" if arg is not True:
                async with asyncio.timeout(PATIENCE):
                    reason = await connection.conn.closed()
                # "closed by peer: 0", or with a reason "closed by peer: why (code 0)"
                assert re.search(r"(\d+)\)?$", reason)[1] == str(arg), reason
                assert await self.hear(on) is None
            case "closed":
                assert await self.hear(on) is None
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
                assert message is None or message["type"] in ("decline", "cancel")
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
                await wait_for(list(want), lambda: self.found() == want)
            case "has_file":
                want = {k: content(v) for k, v in arg.items()}
                await wait_for(list(want), lambda: want.items() <= self.found().items())
            case "file_count":
                await wait_for(f"{arg} files", lambda: len(self.found()) == arg)
            case "asked":
                await wait_for(f"question {arg}", lambda: self.times_asked >= arg)
                assert self.times_asked == arg
            case "unfinished":
                await wait_for("unfinished bytes", lambda: self.unfinished() >= arg if arg else not self.parts())
            case "person":
                if arg == "yes":
                    self.person = "yes"
                    self.yes.set()
                else:
                    self.peer.cancel()
            case "revoke":
                self.peer.revoke(rules.token_id(rules.token_secret(self.tokens[arg])))
            case "forget":
                shutil.rmtree(self.home / "deliveries", ignore_errors=True)
            case "restart":
                await self.stop_peer()
                await self.start_peer()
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
        self.make_tokens()
        try:
            for number, step in enumerate(self.steps, 1):
                try:
                    await self.step(step)
                except Exception as e:
                    e.add_note(f"step {number}: {json.dumps(step)}")
                    raise
        finally:
            await self.stop_peer()
            for endpoint in self.endpoints.values():
                await endpoint.close()


@pytest.mark.parametrize("scenario", SCENARIOS, ids=lambda s: s["name"])
def test_scenario(scenario, tmp_path):
    play(scenario, tmp_path, v2=False)


@pytest.mark.parametrize("scenario", SCENARIOS_V2, ids=lambda s: s["name"])
def test_v2_scenario(scenario, tmp_path):
    play(scenario, tmp_path, v2=True)


def play(scenario, tmp_path, v2):
    # A name that no message holds by chance.
    folder = tmp_path / f"local-{os.urandom(8).hex()}"
    folder.mkdir()

    async def go():
        async with asyncio.timeout(120):
            await Run(scenario, folder, v2).run()

    asyncio.run(go())
