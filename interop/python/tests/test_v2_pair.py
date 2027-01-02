"""Pairing (§11.3): the scenarios of pairing-v2.json, which the Rust crate plays too, and what a peer
that breaks the rules gets."""

import asyncio
from contextlib import contextmanager
import dataclasses
import gc
import json
import os

import iroh
import pytest
from peerdrop_py import peer as peer_module
from peerdrop_py import rules
from peerdrop_py.peer import Peer
from peerdrop_py.rules import Declined, Lost, Malformed
from peerdrop_py.v2 import capability, frames, hello, meet, messages, receive, route, send
from peerdrop_py.v2 import link as links
from peerdrop_py.v2.identity import fingerprint
from peerdrop_py.v2.negotiated import Unsupported
from peerdrop_py.v2.pair import pair, probe
from peerdrop_py.v2.pull import fetch
from peerdrop_py.v2.send import Sending, push
from peerdrop_py.v2.session import Control
from peerdrop_py.v2.trust import KeyChanged, Trust
from test_fixtures import FOLDER, cases
from test_peer import run
from test_v2_code import without_a_token


@contextmanager
def stalled_pipe():
    """Keep a read pending until the test ends. Close the writer first to release it."""
    reader, writer = os.pipe()
    with open(reader, "rb", buffering=0) as source, open(writer, "wb", buffering=0) as sink:
        sink.write(b"x" * 4000)
        yield "endless", source


ALL = json.loads((FOLDER / "pairing-v2.json").read_text("utf-8"))
FOR = capability.X_PAKE_PAIR
OURS = hello.frame_limits(hello.OURS)


async def until(done):
    async with asyncio.timeout(20):
        while not done():
            await asyncio.sleep(0.01)


class Device:
    """An app that hides from strangers and takes nothing from them, and its person."""

    def __init__(self, name, home):
        self.name, self.home = name, home
        self.about = {"app": "test", "device_name": name}
        self.answers = {}  # id of the other peer -> what the person says to a pairing
        self.requests, self.asked, self.to_offers = [], [], "yes"

    async def start(self):
        self.peer = peer = await Peer.open(self.home / "home", True)
        peer.inbox, peer.contacts_only, peer.about = self.home / "in", True, self.about
        peer.ask, peer.confirm = self._ask, self._confirm
        self.serving = asyncio.create_task(peer.serve())
        return self

    async def stop(self):
        self.serving.cancel()
        await asyncio.gather(self.serving, *self.peer.serving, return_exceptions=True)
        await self.peer.endpoint.close()

    async def _ask(self, offer):
        self.asked.append(offer)
        if self.to_offers == "waits":
            await asyncio.Event().wait()
        return self.to_offers == "yes"

    async def _confirm(self, request):
        self.requests.append(request)
        said = self.answers[request["peer"]]
        if said == "waits":
            await asyncio.Event().wait()
        if said and said["replace"]:  # the person was shown the device that this one replaces
            said = said | {"replace": request["key_changed"]["peer"]}
        return said

    @property
    def link(self):
        return without_a_token(self.peer)

    def trusts(self):
        return {r["peer"] for r in self.peer.trust.peers() if r["trust"] == "paired"}

    def files(self):
        inbox = self.home / "in"
        return [f for f in inbox.rglob("*") if f.is_file() and rules.PARTIALS not in f.parts]

    def partial(self):
        folder = self.home / "in" / rules.PARTIALS
        return any(f.stat().st_size for f in folder.glob("**/*") if f.is_file())


def answer(step, who):
    says = step.get("says", {}).get(who, "yes")
    if says == "no":
        return None
    return {"label": step.get("label", {}).get(who), "replace": says == "replace"}


class Play:
    def __init__(self, home):
        self.home, self.devices, self.ids, self.all = home, {}, {}, []
        self.refusals = []  # the reason of each pairing that was declined

    async def add(self, who, name):
        device = await Device(name, self.home / str(len(self.all))).start()
        self.all.append(device)
        self.devices[who], self.ids[who] = device, device.peer.id

    async def step(self, step):
        await getattr(self, step["do"])(**{k: v for k, v in step.items() if k != "do"}, step=step)

    async def pair(self, who, ends, step, warned=(), **_):
        to = self.devices[step["with"]]
        ended = await self._pair(step)
        assert ended == ends, self.refusals
        if ends != "key_changed":
            request = to.requests[-1] if to.requests else {"peer": None}
            got = request["peer"] == self.ids[who] and bool(request["key_changed"])
            assert got == (step["with"] in warned), "the warning"

    async def _pair(self, step, code=None):
        """Plays both sides and both people. Returns how it ended for the one who started."""
        one, to = self.devices[step["who"]], self.devices[step["with"]]
        by_code = step["by"] == "code"
        to.peer.pairing = step["by"]
        to.answers[one.peer.id] = answer(step, step["with"])
        code = (code or to.peer.codes.open(FOR, 60)) if by_code else None
        ours, numbers = answer(step, step["who"]), []

        async def confirm(number, print_):
            assert print_ == fingerprint(to.peer.id)
            numbers.append(number)
            return ours

        try:
            async with asyncio.timeout(20):
                record = await pair(one.peer, to.link, confirm, code)
        except Declined as e:
            ended = "declined"
            self.refusals.append(e.reason)
        except KeyChanged:
            ended = "key_changed"
        else:
            ended = "paired"
            assert record["peer"] == to.peer.id
            assert record["label"] == (ours["label"] or to.name)
        if ours and numbers:
            request = next(r for r in reversed(to.requests) if r["peer"] == one.peer.id)
            assert request["number"] == numbers[0], "both see one number"
            assert bool(numbers[0]) == by_code
            assert request["claims"]["device_name"] == one.name
            assert request["fingerprint"] == fingerprint(one.peer.id)
        return ended

    async def at_once(self, steps, step, wins=None, one_code=False):
        code = self.devices[steps[0]["with"]].peer.codes.open(FOR, 60) if one_code else None
        ended = await asyncio.gather(*(self._pair(one, code) for one in steps))
        assert ended.count("paired") == (len(steps) if wins is None else wins), (ended, self.refusals)

    async def probe(self, who, of, hears, step):
        one, other = self.devices[who].peer, self.devices[of]
        trusted = one.trust.paired(other.peer.id)
        # Trusted ones are found with what was kept of them.
        found = await probe(one, one.trust.link(other.peer.id) if trusted else other.link)
        assert (found and found["device_name"]) == (other.name if hears == "profile" else None)

    async def offer(self, who, to, ends, asked, says, step, during=None):
        one, other = self.devices[who], self.devices[to]
        other.to_offers, before = says, len(other.asked)
        link = other.link
        if ends == "not_paired":
            with pytest.raises(ValueError, match="not paired"):
                one.peer.trust.link(other.peer.id)
            return
        if one.peer.trust.paired(other.peer.id):
            link = one.peer.trust.link(other.peer.id)
        if not during:
            out = await push(one.peer, link, text="hello", about=one.about)
        else:
            with stalled_pipe() as pipe:
                sending = asyncio.create_task(push(one.peer, link, pipe=pipe, about=one.about))
                await until(lambda: len(other.asked) > before and (says != "yes" or other.partial()))
                await self.step(during)
                async with asyncio.timeout(20):
                    out = await sending
        statuses = {i["status"] for i in out["items"]}
        ended = out.get("declined") or ("cancelled" if out["cancelled"] else statuses.pop())
        assert ended == ends, out
        assert (len(other.asked) > before) == asked

    async def trusts(self, step, who=None, count=None):
        for one, peers in (who or {}).items():
            assert self.devices[one].trusts() == {self.ids[p] for p in peers}, one
        for one, number in (count or {}).items():
            assert len(self.devices[one].trusts()) == number, one

    async def unpair(self, who, of, step):
        assert self.devices[who].peer.trust.unpair(self.ids[of])

    async def new_key(self, who, step):
        self.ids[f"old {who}"] = self.ids[who]
        await self.add(who, self.devices[who].name)

    async def restart(self, who, step):
        device = self.devices[who]
        port_file = device.home / "home" / "port"
        port = port_file.read_text()
        async with asyncio.timeout(20):
            while True:
                await device.stop()
                del device.peer
                gc.collect()  # the old endpoint holds its port until it is gone
                await asyncio.sleep(0.05)
                port_file.write_text(port)
                await device.start()
                if port_file.read_text() == port:
                    return

    async def files(self, who, step):
        for one, number in who.items():
            assert len(self.devices[one].files()) == number, one


@cases(ALL["scenarios"])
def test_scenarios(case, tmp_path):
    async def go():
        play = Play(tmp_path)
        try:
            for who, name in ALL["names"].items():
                await play.add(who, name)
            for step in case["steps"]:
                await play.step(step)
        finally:
            for device in play.all:
                await device.stop()

    run(go())


def test_messages():
    def read(message):
        return messages.decode(json.dumps(message).encode(), OURS)

    for case in ALL["messages"]["valid"]:
        assert read(case["message"]) == case["message"]
    for case in ALL["messages"]["malformed"]:
        with pytest.raises(Malformed):
            read(case["message"])


def test_nobody_gets_around_the_switch_or_the_code(tmp_path):
    async def go():
        host, guest = [await Device(n, tmp_path / n).start() for n in ("host", "guest")]

        async def answer_to(said):
            conn = await guest.peer._connect(host.link, frames.ALPN)
            control = Control(await conn.open_bi())
            try:
                for message in (meet.greeting(hello.ours(), FOR), said):
                    await control.say(message)
                    heard = await control.hear(10)
                return heard
            except rules.Lost:
                return None
            finally:
                control.drop()
                conn.close(0, b"")

        async def yes(*_):
            return {}

        bare = {"type": "x-pair", "device_name": "b"}
        assert await answer_to(bare) is None  # it is off
        host.peer.pairing = "code"
        assert await answer_to(bare) == {"type": "decline", "reason": "unauthorized"}
        code = host.peer.codes.open(FOR, 60)
        host.peer.pairing = None  # its codes end with the switch, too
        with pytest.raises(Unsupported, match=FOR):
            await pair(guest.peer, host.link, yes, code)
        assert not host.requests and not host.trusts() and not guest.trusts()
        await host.stop()
        await guest.stop()

    run(go())


@pytest.mark.parametrize("way", ["fetch", "offer", "unpaired_by_the_sender"])
def test_a_yes_right_after_the_unpairing_brings_nothing(tmp_path, monkeypatch, way):
    """§11.3: unpairing works at once. The yes comes in the same second."""
    started = []

    async def never(_, item, *rest):
        started.append(item["id"])

    monkeypatch.setattr(Sending, "_send_file", never)
    monkeypatch.setattr(Sending, "_send_range", never)

    async def play():
        guest, host = [await Device(name, tmp_path / name).start() for name in ("guest", "host")]
        host.peer.pairing, host.answers[guest.peer.id] = "qr", {"label": None, "replace": False}

        async def yes(*_):
            return {"label": None, "replace": None}

        await pair(guest.peer, host.link, yes)
        at, whom = (guest, host) if way == "unpaired_by_the_sender" else (host, guest)

        async def ask(_):
            await asyncio.sleep(0.1)  # the watch on the pairing has looked, and sleeps
            assert at.peer.trust.unpair(whom.peer.id)
            return True

        if way == "fetch":
            share = tmp_path / "share.txt"
            share.write_text("hello")
            host.peer.shared, host.peer.contacts_only = share, False
            out = await fetch(guest.peer, host.link, tmp_path / "got", choose=ask)
        else:
            host.peer.ask = ask
            # More than one range, so a `range_request` comes right behind the `accept`.
            out = await push(guest.peer, host.link, text="hello" * 300_000, digests=True)
        assert not started
        if way == "offer":
            assert out["declined"] == "unauthorized", out
        else:
            assert out["cancelled"] and "error" not in out, out
            assert [i["status"] for i in out["items"]] == ["cancelled"], out
        assert not host.files() and not list(tmp_path.glob("got/*.txt"))
        await guest.stop()
        await host.stop()

    run(play())


def test_a_share_is_not_offered_right_after_the_unpairing(tmp_path, monkeypatch):
    async def play():
        guest, host = [await Device(name, tmp_path / name).start() for name in ("guest", "host")]
        host.peer.trust.pin(guest.peer.id, [], "guest")
        host.peer.shared, host.peer.contacts_only = tmp_path / "share.txt", False
        host.peer.shared.write_text("hello")
        real = send.gather

        def gather(*of):
            assert host.peer.trust.unpair(guest.peer.id)
            return real(*of)

        monkeypatch.setattr(send, "gather", gather)
        out = await fetch(guest.peer, host.link, tmp_path / "got", choose=guest._ask)
        assert out["declined"] == "unauthorized" and not guest.asked, out
        await guest.stop()
        await host.stop()

    run(play())


@pytest.mark.parametrize("by_token", [True, False])
def test_unpairing_ends_a_waiting_question_over_v1(tmp_path, by_token):
    async def play():
        guest, host = [await Device(name, tmp_path / name).start() for name in ("guest", "host")]
        host.peer.contacts_only = False
        host.peer.trust.pin(guest.peer.id, [], "guest")
        link = host.peer.issue("push", host.home / "in") if by_token else host.link

        async def ask(_):
            assert host.peer.trust.unpair(guest.peer.id)
            await asyncio.Event().wait()

        host.peer.ask = ask
        async with asyncio.timeout(10):
            out = await guest.peer.push(link, [], text="in the offer itself")
        assert out["declined"] == "unauthorized" and not host.files(), out
        await guest.stop()
        await host.stop()

    run(play())


@pytest.mark.parametrize("how", ["unpair", "revoke", "cancel"])
@pytest.mark.parametrize("side", ["receiver", "sender"])
@pytest.mark.parametrize("version", [1, 2])
def test_what_ends_at_the_yes_brings_nothing(tmp_path, monkeypatch, version, side, how):
    """The host ends it in the moment of the yes: its own, or the one that just came in. A text is
    whole in the offer, and a file is not."""
    started = []

    async def play():
        guest, host = [await Device(name, tmp_path / name).start() for name in ("guest", "host")]
        host.peer.trust.pin(guest.peer.id, [], "guest")
        file, got = tmp_path / "a.txt", tmp_path / "got"
        file.write_text("hello")
        link = (
            host.peer.issue("push", host.home / "in")
            if side == "receiver"
            else host.peer.issue("pull", file, max_uses=1)
        )
        token = rules.token_id(rules.token_secret(link.token))

        def end():
            {
                "unpair": lambda: host.peer.trust.unpair(guest.peer.id),
                "revoke": lambda: host.peer.revoke(token),
                "cancel": host.peer.cancel,
            }[how]()

        async def ask(_):
            await asyncio.sleep(0.1)  # the watch on the pairing has looked, and sleeps
            end()
            return True

        async def never(_, *rest):
            started.append(rest)

        of = Peer if version == 1 else Sending
        monkeypatch.setattr(of, "_send_file", never)
        if side == "receiver":
            host.peer.ask = ask
            sends = guest.peer.push(link, [], text="hi") if version == 1 else push(guest.peer, link, text="hi")
        else:
            control = peer_module.Control if version == 1 else Control
            name = "receive" if version == 1 else "hear"
            real = getattr(control, name)

            async def reads(self, *rest):
                message = await real(self, *rest)
                if message["type"] == "accept":
                    end()
                return message

            monkeypatch.setattr(control, name, reads)
            sends = guest.peer.fetch(link, got) if version == 1 else fetch(guest.peer, link, got)
        async with asyncio.timeout(20):
            out = await sends
        assert not started and not host.files() and not list(got.glob("*.txt")), out
        if side == "sender" and how != "revoke":
            assert not any("use" in line for line in host.peer.store.read("tokens", token))
        await guest.stop()
        await host.stop()

    run(play())


@pytest.mark.parametrize("how", ["unpair", "revoke"])
@pytest.mark.parametrize("blocked", ["progress", "cancel"])
def test_each_way_to_end_a_share_ends_its_bytes(tmp_path, monkeypatch, how, blocked):
    """Also while a write on stream 0 waits for a receiver that gives no room."""
    stream, say, take = Sending._stream, Control.say, receive.Serving._take
    sends, started, waits, cut, room = [], *(asyncio.Event() for _ in range(4))

    async def streams(self, accept):
        sends.append(self.control)
        self.board.hashed(accept["items"][0]["id"], 1, 1)  # so that there is progress to tell
        await stream(self, accept)

    async def stuck(self, message):
        if self in sends and message["type"] == blocked:
            self.writing = True
            waits.set()
            await room.wait()
        await say(self, message)

    class Slow:
        def __init__(self, stream):
            self._stream = stream

        async def read(self, n):
            started.set()
            await asyncio.sleep(0.02)
            try:
                return await self._stream.read(min(n, 1000))
            except iroh.IrohError:
                cut.set()
                raise

        def __getattr__(self, name):
            return getattr(self._stream, name)

    async def slowly(self, inc, item, header, stream, board):
        return await take(self, inc, item, header, Slow(stream), board)

    async def play():
        guest, host = [await Device(name, tmp_path / name).start() for name in ("guest", "host")]
        host.peer.trust.pin(guest.peer.id, [], "guest")
        file, got = tmp_path / "big.bin", tmp_path / "got"
        file.write_bytes(os.urandom(6_000_000))  # it takes at least 120 s
        link = host.peer.issue("pull", file)
        for of, name, by in (
            (Sending, "_stream", streams), (Control, "say", stuck), (receive.Serving, "_take", slowly),
        ):  # fmt: skip
            monkeypatch.setattr(of, name, by)
        fetching = asyncio.create_task(fetch(guest.peer, link, got))
        async with asyncio.timeout(60):
            await (waits if blocked == "progress" else started).wait()
            if how == "unpair":
                host.peer.trust.unpair(guest.peer.id)
            else:
                host.peer.revoke(rules.token_id(rules.token_secret(link.token)))
            await cut.wait()  # while the write still waits
            room.set()
            out = await fetching
        assert [i["status"] for i in out["items"]] != ["saved"] and not list(got.glob("*.bin")), out
        await guest.stop()
        await host.stop()

    monkeypatch.setattr(frames, "LAST_WORD", 90)
    run(play())


@pytest.mark.parametrize("grant", ["push", "pull"])
def test_unpairing_stops_what_runs_over_v1(tmp_path, monkeypatch, grant):
    """Also what a token let in (§11.3)."""

    async def play():
        guest, host = [await Device(name, tmp_path / name).start() for name in ("guest", "host")]
        host.peer.trust.pin(guest.peer.id, [], "guest")
        file, runs = tmp_path / "a.txt", asyncio.Event()
        file.write_text("hello")

        async def never_ends(*_):
            runs.set()
            await asyncio.Event().wait()

        monkeypatch.setattr(Peer, "_send_file", never_ends)
        link = host.peer.issue(grant, host.home / "in" if grant == "push" else file)
        moves = guest.peer.push(link, [file]) if grant == "push" else guest.peer.fetch(link, tmp_path / "got")
        moving = asyncio.create_task(moves)
        async with asyncio.timeout(10):
            await runs.wait()
            assert host.peer.trust.unpair(guest.peer.id)
            out = await moving
        assert [i["status"] for i in out["items"]] == ["cancelled"], out
        await guest.stop()
        await host.stop()

    run(play())


@pytest.mark.parametrize("how", ["unpair", "cancel"])
@pytest.mark.parametrize("way", ["push", "fetch"])
def test_what_ends_before_the_offer_brings_nothing_over_v1(tmp_path, monkeypatch, way, how):
    """Nobody is asked here: the sender waits to try again, or the fetcher for the offer. A text is
    whole in the offer."""

    async def play():
        guest, host = [await Device(name, tmp_path / name).start() for name in ("guest", "host")]
        guest.peer.trust.pin(host.peer.id, [], "host")
        host.peer.ask, seen = None, []

        def end():
            guest.peer.trust.unpair(host.peer.id) if how == "unpair" else guest.peer.cancel()

        if way == "push":
            link, dials = host.peer.issue("push", host.home / "in"), Peer._dial

            async def dial(self, to):
                if not seen:
                    seen.append(to)
                    raise rules.Lost
                end()
                return await dials(self, to)

            monkeypatch.setattr(Peer, "_dial", dial)
            async with asyncio.timeout(20):
                out = await guest.peer.push(link, [], text="hi")
            assert out["cancelled"] and [i["status"] for i in out["items"]] == ["cancelled"], out
        else:
            (tmp_path / "a.txt").write_text("hello")
            link, shares = host.peer.issue("pull", tmp_path / "a.txt", text="hi"), Peer._share

            async def share(*of):
                end()
                await shares(*of)

            monkeypatch.setattr(Peer, "_share", share)
            async with asyncio.timeout(20):
                try:
                    out = await guest.peer.fetch(link, tmp_path / "got")
                    assert {i["status"] for i in out["items"]} == {"cancelled"}, out
                except Declined as declined:
                    assert how == "unpair" and declined.reason == "unauthorized"
        assert not host.files() and not list(tmp_path.glob("got/*.txt"))
        await guest.stop()
        await host.stop()

    run(play())


def test_an_unpaired_peer_stays_out_where_strangers_may_ask(tmp_path):
    async def go():
        host, guest = [await Device(n, tmp_path / n).start() for n in ("host", "guest")]
        host.peer.contacts_only = False
        record = host.peer.trust.pin(guest.peer.id, [], "guest")
        assert host.peer.trust.unpair(record["peer"]) and not host.peer.trust.unpair(record["peer"])
        assert (await push(guest.peer, host.link, text="hi"))["declined"] == "unauthorized"
        assert (await guest.peer.push(host.link, [], text="hi"))["declined"] == "unauthorized"
        assert not host.asked
        assert await probe(guest.peer, host.link) is None
        stranger = await Device("stranger", tmp_path / "stranger").start()
        assert await probe(stranger.peer, host.link)
        await stranger.stop()
        known = host.peer.trust.peer(guest.peer.id)
        assert known["trust"] == "revoked" and known["revoked"] >= known["paired"]
        await host.stop()
        await guest.stop()

    run(go())


def test_strangers_from_elsewhere_stay_out(tmp_path, monkeypatch):
    """Only a stranger on this network may ask (§9.1). A paired peer and a token holder may come
    from anywhere."""

    async def go():
        host, paired, holder, stranger = [
            await Device(n, tmp_path / n).start() for n in ("host", "paired", "holder", "stranger")
        ]
        host.peer.contacts_only = False
        host.peer.trust.pin(paired.peer.id, [], "paired")
        secret = host.peer.issue("push", host.home / "in" / "by-token")

        async def ends(who, link):
            out = await push(who.peer, link, text="hi")
            return out.get("declined") or out["items"][0]["status"]

        with monkeypatch.context() as away:  # `undo` would also undo what conftest.py patches
            away.setattr(route, "kind", lambda *_: "other_direct")
            away.setattr(peer_module, "LOCAL_PATH", 0.5)
            assert await ends(paired, host.link) == "saved"
            assert await ends(holder, secret) == "saved"
            asked = len(host.asked)
            assert await ends(stranger, host.link) == "unauthorized"
            assert (await stranger.peer.push(host.link, [], text="hi"))["declined"] == "unauthorized"
            assert await probe(stranger.peer, host.link) is None
            assert len(host.asked) == asked
        assert await ends(stranger, host.link) == "saved"
        for device in (host, paired, holder, stranger):
            await device.stop()

    run(go())


def test_half_a_pairing_lets_nobody_in(tmp_path, monkeypatch):
    """§11.3: the last `x-pair` is lost, so only the acceptor stored the other peer. It is not undone:
    each side answers only for what it trusts itself, and pairing again completes it."""

    async def play():
        guest, host = [await Device(name, tmp_path / name).start() for name in ("guest", "host")]
        host.peer.pairing, host.answers[guest.peer.id] = "qr", {"label": None, "replace": False}

        async def yes(*_):
            return {"label": None, "replace": None}

        real = Control.say
        strangers = []

        async def lost(self, message):
            if message["type"] == "x-pair" and message.get("device_name") == "host":
                strangers.append(len(host.peer._places._strangers))
                raise Lost
            await real(self, message)

        monkeypatch.setattr(Control, "say", lost)
        with pytest.raises(Lost):
            await pair(guest.peer, host.link, yes)
        monkeypatch.setattr(Control, "say", real)
        assert (guest.trusts(), host.trusts()) == (set(), {guest.peer.id})
        assert strangers == [0]  # already protected while sending the final reply

        # The acceptor trusts the initiator, and that opens nothing at the initiator.
        out = await push(host.peer, guest.link, text="hi")
        assert out["declined"] == "unauthorized" and not guest.asked and not guest.files(), out
        # The initiator may ask, as the acceptor's person agreed. Without a yes it brings nothing.
        host.to_offers = "no"
        out = await push(guest.peer, host.link, text="hi")
        assert out["declined"] == "user_declined" and len(host.asked) == 1 and not host.files(), out

        await pair(guest.peer, host.link, yes)
        assert (guest.trusts(), host.trusts()) == ({host.peer.id}, {guest.peer.id})
        await guest.stop()
        await host.stop()

    run(play())


def test_a_pairing_opens_no_share(tmp_path):
    """Pairing gives access to no share (§11.3): a stranger on this network may fetch it, and a
    paired peer may too, but only as one."""

    async def go():
        host, guest = [await Device(n, tmp_path / n).start() for n in ("host", "guest")]
        (tmp_path / "a.txt").write_text("hello")
        host.peer.shared = tmp_path / "a.txt"
        host.peer.trust.pin(guest.peer.id, [], "guest")
        link = dataclasses.replace(host.link, mode="pull")

        async def ends():
            out = await fetch(guest.peer, link, tmp_path / "got")
            return out.get("declined") or out["items"][0]["status"]

        assert await ends() == "unauthorized"  # contacts only
        host.peer.contacts_only = False
        assert await ends() == "saved"
        await host.stop()
        await guest.stop()

    run(go())


@pytest.mark.parametrize("says", ["waits", "yes"])
@pytest.mark.parametrize("gone", ["pairing", "token"])
def test_a_pairing_and_a_token_are_two_ways_in(tmp_path, gone, says):
    """Each lets the peer in, and each ends, by itself."""

    async def go():
        host, guest = [await Device(n, tmp_path / n).start() for n in ("host", "guest")]
        id, secret = guest.peer.id, host.peer.issue("push", host.home / "in" / "by-token")
        host.peer.trust.pin(id, [], "guest")

        def unpair():
            assert host.peer.trust.unpair(id)

        def revoke():
            host.peer.revoke(rules.token_id(rules.token_secret(secret.token)))

        async def ends(link, **what):
            async with asyncio.timeout(20):
                out = await push(guest.peer, link, **(what or {"text": "hi"}))
            statuses = {i["status"] for i in out["items"]}
            return out.get("declined") or ("cancelled" if out["cancelled"] else statuses.pop())

        assert [await ends(host.link), await ends(secret)] == ["saved", "saved"]
        host.to_offers, before = says, len(host.asked)
        with stalled_pipe() as pipe:
            sending = asyncio.create_task(ends(secret, pipe=pipe))
            running = host.home / "in" / "by-token" / rules.PARTIALS
            await until(lambda: len(host.asked) > before and (says != "yes" or any(running.glob("**/*"))))
            unpair() if gone == "pairing" else revoke()
            refused = {"pairing": "unauthorized", "token": "token_invalid"}
            assert await sending == ("cancelled" if says == "yes" else refused[gone])

        # The other way stands, and does not stand in for the one that is gone.
        host.to_offers = "yes"
        last = [await ends(host.link), await ends(secret)]
        assert last == (["unauthorized", "saved"] if gone == "pairing" else ["saved", "token_invalid"])
        revoke() if gone == "pairing" else unpair()
        before = len(host.asked)
        assert [await ends(host.link), await ends(secret)] == ["unauthorized", "token_invalid"]
        assert len(host.asked) == before
        await host.stop()
        await guest.stop()

    run(go())


def test_a_probe_finds_a_peer_by_its_name_alone(tmp_path):
    """#67: an invitation with only a host name, which the probe looks up as a transfer does."""

    async def go():
        host = await Device("host", tmp_path / "host").start()
        host.peer.contacts_only = False
        stranger = await Device("stranger", tmp_path / "stranger").start()
        link = host.link
        ports = {a.rpartition(":")[2] for a in link.addrs}
        hosts = [f"localhost:{port}" for port in ports]
        named = links.Link(link.peer, link.mode, [], [], None, hosts)
        shown = await probe(stranger.peer, named)
        assert shown and shown["device_name"] == "host"
        await stranger.stop()
        await host.stop()

    run(go())


def test_a_record_removed_while_listed_is_left_out(tmp_path, monkeypatch):
    (tmp_path / "peers").mkdir()
    (tmp_path / "peers" / "gone.json").write_text("{}")
    monkeypatch.setattr(Trust, "_read", lambda self, name: None)  # it went between the glob and the read
    assert Trust(tmp_path).peers() == []
    assert Trust(tmp_path).key_changed("laptop", "someone") is None


def test_a_link_with_a_secret_proves_it(tmp_path):
    """The initiator proves the secret of the link that it scanned, so that a host without a person
    can let in only those it gave one (§11.3)."""

    async def go():
        host, guest = [await Device(n, tmp_path / n).start() for n in ("host", "guest")]
        host.peer.pairing = "qr"
        host.answers[guest.peer.id] = {"label": None, "replace": False}
        secret, other = rules.new_token(), rules.new_token()

        async def yes(number, print_):
            return {"label": None, "replace": False}

        await pair(guest.peer, host.link, yes)
        assert "proves" not in host.requests[-1]
        await pair(guest.peer, dataclasses.replace(host.link, token=secret), yes)
        proves = host.requests[-1]["proves"]
        assert proves(secret) and not proves(other)
        await host.stop()
        await guest.stop()

    run(go())


def test_a_pairing_that_nobody_answers_was_not_declined(tmp_path, monkeypatch):
    """§11.3: the acceptor says `no_answer`, and nothing is stored."""

    async def go():
        a, b = [await Device(name, tmp_path / name).start() for name in ("a", "b")]
        try:
            a.peer.pairing = "qr"
            a.answers[b.peer.id] = "waits"

            async def confirm(number, print_):
                return {"label": None, "replace": False}

            monkeypatch.setattr(frames, "ANSWER", 0.2)
            with pytest.raises(Declined, match="no_answer"):
                await pair(b.peer, a.link, confirm)
            assert not a.trusts() and not b.trusts()
        finally:
            await asyncio.gather(a.stop(), b.stop())

    run(go())


def test_a_link_with_a_secret_needs_a_challenge(tmp_path, monkeypatch):
    """Review for #169: without one there is no proof, and no `x-pair` goes out without it (§11.3)."""

    async def go():
        host, guest = [await Device(n, tmp_path / n).start() for n in ("host", "guest")]
        try:
            host.peer.pairing = "qr"
            host.answers[guest.peer.id] = {"label": None, "replace": False}
            ours = hello.ours

            def without(*args, **kwargs):
                made = ours(*args, **kwargs)
                del made["challenge"]
                made["capabilities"] = [c for c in made["capabilities"] if c != "token"]
                return made

            monkeypatch.setattr(hello, "ours", without)
            asked = []

            async def yes(number, print_):
                asked.append(print_)
                return {"label": None, "replace": False}

            with pytest.raises(Unsupported):
                await pair(guest.peer, dataclasses.replace(host.link, token=rules.new_token()), yes)
            assert not asked and not host.requests and not guest.trusts()
            await pair(guest.peer, host.link, yes)  # a link without a secret needs none
            # An initiator that proves something all the same proved nothing.
            auth = {"token_id": "00" * 8, "mac": "00" * 32}
            monkeypatch.setattr("peerdrop_py.v2.pair._yes", lambda peer: {"type": "x-pair", "auth": auth})
            await pair(guest.peer, host.link, yes)
            assert all("proves" not in request for request in host.requests)
        finally:
            await asyncio.gather(host.stop(), guest.stop())

    run(go())
