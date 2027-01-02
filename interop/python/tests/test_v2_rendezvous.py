"""Meeting by code across networks (§11.12): the shared vectors, and what goes wrong between two peers.

All volunteers listen on 127.0.0.1. The addresses that their names give are made up and never dialled."""

import asyncio
import json
import secrets
import time
import traceback
from contextlib import AsyncExitStack, asynccontextmanager, suppress
from types import SimpleNamespace

import pytest
from blake3 import blake3
from jsonschema import Draft202012Validator
from nacl.signing import SigningKey

from peerdrop_py import rendezvous
from peerdrop_py.peer import Peer, Store
from peerdrop_py.rules import Lost, Malformed
from peerdrop_py.v2 import capability, relays
from peerdrop_py.v2 import rendezvous as rules
from peerdrop_py.v2.code import Codes, parse
from peerdrop_py.v2.link import Link
from peerdrop_py.v2.send import push
from test_fixtures import FOLDER, cases
from test_peer import run

ALL = json.loads((FOLDER / "rendezvous-v2.json").read_text("utf-8"))
SCHEMA = json.loads((FOLDER / "../schema/x-rendezvous.schema.json").read_text("utf-8"))
MESSAGE = Draft202012Validator(SCHEMA)
REQUEST = Draft202012Validator({"$schema": SCHEMA["$schema"], "$ref": "#/$defs/request", "$defs": SCHEMA["$defs"]})
ANSWER = Draft202012Validator({"$schema": SCHEMA["$schema"], "$ref": "#/$defs/answer", "$defs": SCHEMA["$defs"]})
NOW = 1766102400 + 300  # the middle of a bucket
LEXICAL = {"not JSON", "seconds with a point", "a field given twice"}  # beyond a schema


class Volunteer:
    """One that follows the rules, without their limits on a minute and a start. `wrong` breaks them."""

    def __init__(self, number, wrong=None, access=None):
        self.access = access  # of the group, if this is its directory
        self.signer = SigningKey(blake3(f"volunteer {number}".encode()).digest())
        self.key = self.signer.verify_key.encode().hex()
        self.name, self.address = f"v{number}.example", f"5.6.{number}.1"
        self.wrong, self.held, self.heard, self.clock = wrong, {}, [], lambda: NOW

    def entry(self, roles=("relay", "rendezvous"), lasts=7200):
        body = {"key": self.key, "url": f"https://{self.name}/", "signed": NOW - 60, "expires": NOW + lasts}
        return relays.sign(self.signer.encode(), body | {"roles": list(roles)})

    def answer(self, said):
        if self.access and said.get("access") != self.access:
            return {"type": "x-rendezvous_refused", "reason": "denied"}
        now, place = self.clock(), said["locator"]
        held = self.held.get(place)
        if held and held["until"] <= now:
            held = self.held.pop(place) and None

        def refused(reason):
            return {"type": "x-rendezvous_refused", "reason": reason}

        if said["type"] == "x-rendezvous_register":
            if held and (held["owner"], held["hint"]) != (said["owner"], said["hint"]):
                return refused("taken")
            until = max(held["until"] if held else 0, now + said["seconds"])
            self.held[place] = (held or {"caller": None}) | {**said, "until": until}
            return {"type": "x-rendezvous_held", "seconds": until - now}
        if not held or not held["hint"]:
            return refused("unknown")
        if said["type"] == "x-rendezvous_release":
            if held["owner"] != said["owner"]:
                return refused("unknown")
            held["hint"] = None
            return {"type": "x-rendezvous_held", "seconds": 0}
        if (held["caller"] or said["caller"]) != said["caller"]:
            return refused("crowded")
        held["caller"] = said["caller"]
        return {"type": "x-rendezvous_hint", "hint": held["hint"], "seconds": held["until"] - now}

    async def serve(self, reader, writer):
        head = await reader.readuntil(b"\r\n\r\n")
        said = json.loads(await reader.readexactly(int(head.lower().split(b"content-length: ")[1].split(b"\r")[0])))
        assert head.startswith(b"POST /.well-known/peerdrop/rendezvous ")
        assert b"\r\nContent-Type: application/json\r\n" in head and b"\r\norigin:" not in head.lower()
        REQUEST.validate(said)
        self.heard.append(said)
        status, body = b"200 OK", json.dumps(self.answer(said)).encode()
        if self.wrong == "silent":
            await reader.read()  # until the other side gives up
        elif self.wrong == "redirect":
            status = b"302 Found\r\nLocation: https://v1.example/"
        elif self.wrong == "long":
            body += b" " * 1024
        elif self.wrong and said["type"].endswith(("lookup", "register")):
            body = json.dumps(self.wrong).encode()
        writer.write(b"HTTP/1.1 " + status + b"\r\nContent-Type: application/json\r\n\r\n" + body)
        await writer.drain()
        writer.close()


class World(rendezvous.World):
    """Names lead to made-up addresses, and those to volunteers here. The peers' own are on loopback."""

    def __init__(self, volunteers, ahead=0, lost=()):
        self.at = {v.address: v for v in volunteers}
        self.names = {v.name: v.address for v in volunteers}
        self.time, self.lost, self.asked, self.ports = NOW + ahead, set(lost), [], {}
        self.hanging = set()  # names without an answer

    def now(self):
        return self.time

    def public(self, address):
        return address.startswith("127.") or address == "::1" or rules.public(address)

    async def look_up(self, name, port):
        self.asked.append(name)
        if name in self.hanging:
            await asyncio.Event().wait()
        return [self.names[name]] if name in self.names else []

    async def connect(self, address, port, name):
        self.asked.append(address)
        if address in self.lost:
            raise ConnectionRefusedError
        return await asyncio.open_connection("127.0.0.1", self.ports[address], limit=4096)

    @asynccontextmanager
    async def running(self):
        async with AsyncExitStack() as servers:
            for address, volunteer in self.at.items():
                server = await asyncio.start_server(volunteer.serve, "127.0.0.1")
                await servers.enter_async_context(server)
                self.ports[address] = server.sockets[0].getsockname()[1]
            yield self


@asynccontextmanager
async def two_peers(home, **options):
    """A listener that takes files by code, and a caller, with keys for one meeting."""
    a = await Peer.open(home / "a", True, throwaway=secrets.token_bytes(32), **options)
    b = await Peer.open(home / "b", throwaway=secrets.token_bytes(32), **options)
    a.inbox, a.short_code = home / "in", True

    async def yes(_):
        return True

    a.ask = yes
    serving = asyncio.create_task(a.serve())
    try:
        yield a, b
    finally:
        serving.cancel()
        await b.endpoint.close()
        await a.endpoint.close()


def ring(size=8, wrong=None):
    return [Volunteer(n, wrong) for n in range(1, size + 1)]


def entries(volunteers):
    return [v.entry() for v in volunteers]


ACCESS = ALL["directory"]["access"]


def directory(wrong=None, address="5.6.9.1"):
    """The one of a group, as the volunteer that it also is, and as a person enters it."""
    there = Volunteer(9, wrong, ACCESS)
    there.address = address
    return there, rendezvous.Directory(f"https://{there.name}/", ACCESS)


# --- the vectors ---


def test_the_schema_is_one():
    Draft202012Validator.check_schema(SCHEMA)


@cases([{"name": repr(case["typed"]), **case} for case in ALL["codes"]])
def test_codes(case):
    if not case["code"]:
        with pytest.raises(ValueError):
            parse(case["typed"], ring=True)
        return
    code = parse(case["typed"], ring=True)
    assert (code.text, code.locator, code.slot) == (case["code"], case["locator"], case["slot"])
    assert "abandon" not in repr(code)
    with pytest.raises(ValueError):  # a device without the experiment knows no such code
        parse(case["typed"])


def test_addresses():
    for case in ALL["addresses"]:
        assert rules.public(case["address"]) == case["public"], case["address"]


@cases(ALL["rankings"])
def test_rankings(case):
    order = rules.ranking(case["addresses"], case["locator"], case["now"] // 600)
    assert order == case["ranking"]
    networks = set()
    assert [key for key in order if rules.takes_place(case["addresses"][key], networks)][:5] == case["places"]


@cases(ALL["reached"])
def test_where_a_volunteer_is_reached(case):
    assert rules.takes_place(case["addresses"], set()) == case["reached"]


def test_how_many_have_to_hold_a_hint():
    for case in ALL["enough"]:
        assert rules.enough(case["valid"], case["held"]) == case["enough"], case


@cases(ALL["holders"])
def test_who_holds_a_hint_first(case):
    assert rules.holders_first(case["places"], case["relays"]) == case["order"]


def test_buckets():
    for case in ALL["buckets"]:
        assert rules.buckets(case["now"]) == case["buckets"], case["now"]


@cases(ALL["hints"])
def test_hints(case):
    if case["valid"]:
        rules.read_hint(case["hint"])
    else:
        with pytest.raises(ValueError):
            rules.read_hint(case["hint"])


@pytest.mark.parametrize("group", ["requests", "answers"])
def test_messages(group):
    form = REQUEST if group == "requests" else ANSWER
    for case in ALL[group]["valid"]:
        form.validate(json.loads(case["text"]))
        if group == "answers":
            assert rules.answer(case["text"].encode())["type"] == json.loads(case["text"])["type"]
    for case in ALL[group]["malformed"]:
        if case["name"] not in LEXICAL:
            assert not form.is_valid(json.loads(case["text"])), case["name"]
        if group == "answers":
            with pytest.raises(Malformed):
                rules.answer(case["text"].encode())


@cases(ALL["volunteer"])
def test_what_a_volunteer_answers(case):
    """The volunteer of these tests follows the vectors, but for the limits that it leaves out."""
    volunteer = Volunteer(1)
    for step in case["steps"]:
        if step["answer"] != 400:
            REQUEST.validate(step["send"])
            ANSWER.validate(step["answer"])
        if step["answer"] in (400, {"type": "x-rendezvous_refused", "reason": "busy"}):
            continue
        volunteer.clock = lambda at=step["at"]: at
        assert volunteer.answer(step["send"]) == step["answer"], step


@cases([{"name": repr(case["address"]), **case} for case in ALL["directory"]["addresses"]])
def test_the_address_of_a_directory(case):
    if case["host"]:
        assert rules.directory_address(case["address"]) == (case["host"], case["port"])
        assert ACCESS not in repr(rendezvous.Directory(case["address"], ACCESS))
        return
    with pytest.raises(ValueError) as refused:
        rendezvous.Directory(case["address"], ACCESS)
    assert "made-up" not in str(refused.value)


@pytest.mark.parametrize("host", [f"[{ACCESS}]", "192.168.1.256"])
def test_a_bad_directory_address_stays_out_of_the_traceback(host):
    with pytest.raises(ValueError, match="bad address of a directory") as refused:
        rules.directory_address(f"https://{host}/")
    assert host.strip("[]") not in "".join(traceback.format_exception(refused.value))


@pytest.mark.parametrize("access", [None, 4, "", ACCESS[:-1], ACCESS + "0", "AB" * 32, ACCESS + "\n"])
def test_a_token_that_is_none(access):
    with pytest.raises(ValueError) as refused:
        rendezvous.Directory("https://meet.example/", access)
    assert str(refused.value) == "bad access token"


def test_which_policy_asks_whom():
    for case in ALL["directory"]["policies"]:
        policy, dns = case["policy"], case["dns"]
        assert rules.asks_volunteers(policy) == case["volunteers"], case
        assert rules.asks_directory(policy, "meet.example", dns) == case["by_name"], case
        assert rules.asks_directory(policy, "192.168.1.4", dns) == case["by_address"], case
        assert rules.asks_directory(policy, "fd00::4", dns) == case["by_address"], case


@cases(ALL["directory"]["hints"])
def test_a_hint_of_a_directory(case):
    try:
        link = rules.read_hint(case["hint"])
    except ValueError:
        assert case["left"] is None and not case["taken"]
        return
    link = rules.usable(link, case["policy"], case["relays"], case["own"], case["dns"])
    assert [link.relays, link.addrs] == case["left"]
    names = [rules.relay_name(url)[0] for url in link.relays]
    assert names == case["looked_up"]
    found = [case["addresses"].get(name, []) for name in names]
    fine = all(addresses and all(map(rules.public, addresses)) for addresses in found)
    assert (bool(link.relays + link.addrs) and fine) == case["taken"]


@cases(ALL["directory"]["requests"])
def test_requests_to_a_directory(case):
    form = Draft202012Validator(
        {"$schema": SCHEMA["$schema"], "$ref": "#/$defs/directory_request", "$defs": SCHEMA["$defs"]}
    )
    if isinstance(case["answer"], dict):
        ANSWER.validate(case["answer"])
        assert Volunteer(1, access=ACCESS).answer(json.loads(case["text"])) == case["answer"]
        # A schema can't know the token itself.
        other = case["name"] in ("another token",)
        assert form.is_valid(json.loads(case["text"])) == (other or case["answer"]["reason"] == "unknown")


@cases(ALL["directory"]["rows"])
def test_what_a_directory_answers(case):
    there = Volunteer(1, access=ACCESS)
    for step in case["steps"]:
        if step["answer"] != {"type": "x-rendezvous_refused", "reason": "busy"}:
            there.clock = lambda at=step["at"]: at
            assert there.answer(step["send"]) == step["answer"], step


# --- what each side does ---


def test_a_hint_holds_what_is_public_and_fits():
    peer = "ab" * 32
    addrs = ["192.168.1.4:1", "1.2.3.4:1", "127.0.0.1:1", "100.101.102.103:1", "[2606:1:2::4]:1", "[fe80::1]:1"]
    text = rules.write_hint(peer, ["https://relay.example./"], addrs)
    link = rules.read_hint(text)
    assert (link.peer, link.relays, link.addrs) == (peer, ["https://relay.example./"], ["1.2.3.4:1", "[2606:1:2::4]:1"])
    assert len(rules.write_hint(peer, [], [f"1.2.3.{n}:4000" for n in range(99)])) <= 512
    with pytest.raises(ValueError, match="no public address"):
        rules.write_hint(peer, [], ["192.168.1.4:1", "127.0.0.1:1"])
    # Volunteers are strangers: no password or token of a relay gets to them.
    secret = ["https://me:made-up@relay.example/", "https://relay.example/?made-up", "https://relay.example/made-up"]
    assert "made-up" not in rules.write_hint(peer, secret, ["1.2.3.4:1"])


def test_a_meeting_with_a_volunteer_lost_and_one_that_only_one_side_knows(tmp_path):
    async def go():
        volunteers = ring()
        async with two_peers(tmp_path) as (a, b), World(volunteers).running() as world:
            async with rendezvous.showing(a, entries(volunteers[:7]), 300, world) as code:
                holders = [v for v in volunteers if v.held]
                assert len(holders) == 3
                assert len({v.heard[0]["owner"] for v in holders}) == 3
                assert all(code.text not in json.dumps(v.heard) for v in volunteers)
                assert parse(code.text, ring=True) == code
                world.lost = {holders[0].address}
                link = await rendezvous.find(b, code, entries(volunteers[1:]), world)
                assert link.peer == a.id
                out = await push(b, link, text="hi", code=code)
                assert out["items"][0]["status"] == "saved"
                # A code works once, however often it is found.
                again = await push(b, await rendezvous.find(b, code, entries(volunteers), world), text="hi", code=code)
                assert "items" not in again or again["items"][0]["status"] != "saved"
                world.lost = set()
            assert not [v for v in volunteers if any(held["hint"] for held in v.held.values())]

    run(go())


def test_a_peer_has_another_identity_for_a_meeting(tmp_path):
    async def go():
        key = secrets.token_bytes(32)
        ids = []
        for throwaway in (None, key, key):
            peer = await Peer.open(tmp_path, throwaway=throwaway)
            ids.append(peer.id)
            await peer.endpoint.close()
        assert ids[0] != ids[1] == ids[2]  # so a retry in the same process can resume
        assert key not in b"".join(p.read_bytes() for p in tmp_path.rglob("*") if p.is_file())

    run(go())


def test_nobody_answers(tmp_path, monkeypatch):
    monkeypatch.setattr(rendezvous, "WITHIN", 1)

    async def go():
        for wrong in (None, "silent", "redirect", "long"):
            volunteers = ring(wrong=wrong)
            lost = {v.address for v in volunteers} if wrong is None else ()
            async with two_peers(tmp_path / str(wrong)) as (a, b), World(volunteers, lost=lost).running() as world:
                monkeypatch.setattr(rendezvous, "ONE", 0.5)
                since = time.monotonic()
                with pytest.raises(Lost, match="too few"):
                    async with rendezvous.showing(a, entries(volunteers), 300, world):
                        pass
                with pytest.raises(Lost, match="no volunteer"):
                    await rendezvous.find(b, parse("1-2-3-able-able-able", ring=True), entries(volunteers), world)
                assert time.monotonic() - since < 5
                # Only volunteers were asked: no other name, and nobody that a redirect names.
                assert set(world.asked) <= set(world.names) | set(world.at)

    run(go())


@pytest.mark.parametrize("lost", ["gone", "silent", "nameless"])
def test_a_meeting_ends_in_time_when_every_volunteer_is_lost(tmp_path, monkeypatch, lost):
    """They held the hint, and then none of them answers."""
    for name, seconds in (("WITHIN", 2), ("ONE", 0.8), ("NAME", 0.4)):
        monkeypatch.setattr(rendezvous, name, seconds)

    async def go():
        volunteers = ring(rules.PLACES)
        async with two_peers(tmp_path) as (a, b), World(volunteers).running() as world:

            @asynccontextmanager
            async def ends_within(seconds, match):
                since = time.monotonic()
                with pytest.raises(Lost, match=match):
                    yield
                assert time.monotonic() - since < seconds + 0.5

            async with rendezvous.showing(a, entries(volunteers), 300, world) as code:
                assert (await rendezvous.find(b, code, entries(volunteers), world)).peer == a.id
                heard = sum(len(v.heard) for v in volunteers)
                if lost == "gone":
                    world.lost = set(world.at)
                elif lost == "nameless":
                    world.hanging = set(world.names)
                for v in volunteers:
                    v.wrong = "silent"
                async with ends_within(rendezvous.WITHIN, "no volunteer knows"):
                    await rendezvous.find(b, code, entries(volunteers), world)
                assert a.codes._read(f"slot-{code.slot}")["guesses"] == 0
                since = time.monotonic()
            assert time.monotonic() - since < rendezvous.ONE + 0.5
            # The clock starts once the code is made, as that takes long on a busy computer.
            opens, made = a.codes.open_with_expiry, []

            def opened(*args, **more):
                code = opens(*args, **more)
                made.append(time.monotonic())
                return code

            monkeypatch.setattr(a.codes, "open_with_expiry", opened)
            with pytest.raises(Lost, match="too few"):
                async with rendezvous.showing(a, entries(volunteers), 300, world):
                    pass
            assert time.monotonic() - made[0] < rendezvous.WITHIN + rendezvous.ONE + 0.5
            assert len(made) == 1
            if lost == "gone":
                assert sum(len(v.heard) for v in volunteers) == heard
            # Nobody else was asked, and nothing came to the listener.
            assert set(world.asked) <= set(world.names) | set(world.at)
            assert not list((tmp_path / "in").rglob("*"))

    run(go())


def test_a_hint_with_only_a_relay_ends_at_once(tmp_path):
    """This peer dials no relay, so for it the relay of a hint is always lost."""

    async def go():
        async with two_peers(tmp_path) as (a, b):
            hint = f"peerdrop://v2/{a.id}?m=push&r=https://relay.example/"
            volunteers = ring(3, wrong={"type": "x-rendezvous_hint", "hint": hint, "seconds": 9})
            async with World(volunteers).running() as world:
                world.names["relay.example"] = "1.2.3.4"
                code = await asyncio.to_thread(a.codes.open, capability.X_SHORT_CODE, 300, ring=True)
                link = await rendezvous.find(b, code, entries(volunteers), world)
                since = time.monotonic()
                out = await push(b, link, text="hi", code=code)
                assert time.monotonic() - since < 5
                assert out["error"] == "connection_lost"
                assert [item["status"] for item in out["items"]] == ["not_delivered"]
                assert a.codes._read(f"slot-{code.slot}")["guesses"] == 0
                assert "1.2.3.4" not in world.asked
                assert not list((tmp_path / "in").rglob("*"))

    run(go())


def test_two_holders_are_enough_when_a_third_is_silent_to_the_end(tmp_path, monkeypatch):
    monkeypatch.setattr(rendezvous, "WITHIN", 1)  # less than ONE, so that the round ends first
    monkeypatch.setattr(rendezvous, "ONE", 2)

    async def go():
        volunteers = ring()

        def first_is_silent(self, said, answer=Volunteer.answer):
            if not any(v.wrong for v in volunteers):
                self.wrong = "silent"
            return answer(self, said)

        monkeypatch.setattr(Volunteer, "answer", first_is_silent)
        async with two_peers(tmp_path) as (a, _), World(volunteers).running() as world:
            async with rendezvous.showing(a, entries(volunteers), 300, world):
                assert len([v for v in volunteers if v.held and not v.wrong]) == 2

    run(go())


def test_names_that_never_answer_do_not_cost_the_volunteers_that_were_found(tmp_path, monkeypatch):
    """Of 15 volunteers 11 have such a name: each group of five has one of those, and no group fills the places."""
    groups = rules.NAMES // rules.PLACES
    assert groups * rendezvous.NAME + rendezvous.ONE <= rendezvous.WITHIN
    for name, seconds in (("WITHIN", 2), ("ONE", 0.8), ("NAME", 0.4)):
        monkeypatch.setattr(rendezvous, name, seconds)

    async def go():
        volunteers = ring(rules.NAMES)
        async with two_peers(tmp_path) as (a, b), World(volunteers).running() as world:
            world.hanging = {v.name for v in volunteers[4:]}
            async with rendezvous.showing(a, entries(volunteers), 300, world) as code:
                world.asked.clear()
                link = await rendezvous.find(b, code, entries(volunteers), world)
                assert link.peer == a.id
                # Two buckets share one lookup of each name.
                assert [world.asked.count(v.name) for v in volunteers] == [1] * len(volunteers)

    run(go())


@pytest.fixture
def listener(tmp_path):
    # No transfer here. Only the volunteer needs a socket.
    addr = SimpleNamespace(direct_addresses=lambda: ["127.0.0.1:4000"])
    return SimpleNamespace(
        endpoint=SimpleNamespace(addr=lambda: addr),
        codes=Codes(tmp_path),
        id="ab" * 32,
        throwaway=secrets.token_bytes(32),
        route_policy="auto",
    )


def test_registration_across_a_deadline(listener):
    async def go():
        volunteers = ring(1)
        volunteer = volunteers[0]
        async with World(volunteers).running() as world:

            def show(lifetime):
                return rendezvous.showing(listener, entries(volunteers), lifetime, world)

            with pytest.raises(Lost):
                async with show(0):
                    pytest.fail("showed a code with no time left")
            assert not volunteer.heard
            volunteer.wrong = {"type": "x-rendezvous_held", "seconds": 0}
            with pytest.raises(Lost):
                async with show(60):
                    pytest.fail("counted a release as a registration")
            volunteer.wrong = None
            answer = volunteer.answer

            def slow(message):
                reply = answer(message)
                if message["type"].endswith("register"):
                    world.time += 1
                return reply

            volunteer.answer = slow
            with pytest.raises(Lost):
                async with show(1):
                    pytest.fail("the reply came after expiry")
            world.time = NOW + 299
            volunteer.heard.clear()
            async with show(60):
                async with asyncio.timeout(3):
                    while len(volunteer.heard) < 2:
                        await asyncio.sleep(0.01)
                assert [m["seconds"] for m in volunteer.heard] == [60, 59]

    run(go())


def test_a_hint_ends_with_its_code_after_an_hour(tmp_path):
    async def go():
        volunteers = ring()
        async with two_peers(tmp_path) as (a, _), World(volunteers).running() as world:
            naps = []

            async def sleep(seconds):
                naps.append(seconds)
                world.time = NOW + 3600

            world.sleep = sleep
            async with rendezvous.showing(a, entries(volunteers), 7200, world):
                await asyncio.sleep(0.2)
                assert len(naps) == 1
                assert sum(len(v.heard) for v in volunteers) == 3

    run(go())


def test_entries_can_end_during_the_merge_and_before_renewal(listener):
    async def go():
        volunteers = ring(4)
        first, second, *long = volunteers
        known = [first.entry(lasts=1), second.entry(lasts=200), *entries(long)]
        async with World(volunteers, ahead=1).running() as world:
            start = iter([NOW])  # the first entry expires just as the list is merged
            world.now = lambda: next(start, world.time)
            renewed = asyncio.Event()

            async def sleep(seconds):
                if world.time > NOW + 1:
                    renewed.set()
                    await asyncio.Event().wait()
                world.time += seconds

            world.sleep = sleep
            async with rendezvous.showing(listener, known, 600, world):
                async with asyncio.timeout(10):
                    await renewed.wait()
                assert [world.asked.count(v.name) for v in volunteers] == [0, 1, 2, 2]

    run(go())


def test_one_holder_is_enough_only_in_a_list_of_fewer_than_three(tmp_path):
    """All are in one network, so there is one place."""

    async def go():
        async with two_peers(tmp_path) as (a, _):
            for size, expired, enough in ((2, 0, True), (3, 0, False), (3, 1, True)):
                volunteers = ring(size)
                for n, v in enumerate(volunteers, 1):
                    v.address = f"5.6.7.{n}"
                known = [v.entry(lasts=1 if n < expired else 7200) for n, v in enumerate(volunteers)]
                async with World(volunteers, ahead=1).running() as world:
                    with suppress(Lost):
                        async with rendezvous.showing(a, known, 60, world):
                            assert enough
                            continue
                    assert not enough
                    asked = [said["type"] for v in volunteers for said in v.heard]
                    assert asked == ["x-rendezvous_register", "x-rendezvous_release"]

    run(go())


def test_a_volunteer_is_asked_only_where_it_counts(tmp_path):
    async def go():
        volunteers = ring()
        async with two_peers(tmp_path) as (a, b), World(volunteers).running() as world:
            look_up = world.look_up

            async def two_places(name, port):
                return ["9.9.9.9", *await look_up(name, port)]

            world.look_up = two_places
            async with rendezvous.showing(a, entries(volunteers), 60, world) as code:
                assert (await rendezvous.find(b, code, entries(volunteers), world)).peer == a.id
            assert "9.9.9.9" not in world.asked

    run(go())


def test_a_volunteer_that_is_busy_is_asked_once(tmp_path):
    async def go():
        volunteers = ring(wrong={"type": "x-rendezvous_refused", "reason": "busy"})
        async with two_peers(tmp_path) as (a, b), World(volunteers).running() as world:
            with pytest.raises(Lost, match="no volunteer"):
                await rendezvous.find(b, parse("1-2-3-able-able-able", ring=True), entries(volunteers), world)
            assert {len(v.heard) for v in volunteers} == {0, 1}
            for v in volunteers:
                v.heard = []
            with pytest.raises(Lost, match="too few"):
                async with rendezvous.showing(a, entries(volunteers), 300, world):
                    pass
            asked = [[said["type"] for said in v.heard] for v in volunteers if v.heard]
            assert asked == [["x-rendezvous_register", "x-rendezvous_release"]] * 5

    run(go())


def test_a_code_for_the_ring_works_by_its_slot_without_a_volunteer(tmp_path):
    async def go():
        async with two_peers(tmp_path) as (a, b):
            code = a.codes.open(capability.X_SHORT_CODE, 60, ring=True)
            near = Link(a.id, "push", [], a.endpoint.addr().direct_addresses(), None)  # as `nearby` finds it
            out = await push(b, near, text="hi", code=code)
            assert out["items"][0]["status"] == "saved"
            with pytest.raises(ValueError, match="one network"):
                await rendezvous.find(b, parse("417-able-able-able"), entries(ring()), World([]))

    run(go())


@pytest.mark.parametrize("at", [0, 119, 300, 481, 599])
def test_clocks_that_differ_by_two_minutes(tmp_path, at):
    async def go():
        volunteers = ring()
        shift = at - 300
        for v in volunteers:
            v.clock = lambda: NOW + shift
        async with two_peers(tmp_path) as (a, b), World(volunteers, shift).running() as world:
            async with rendezvous.showing(a, entries(volunteers), 300, world) as code:
                for skew in (-120, 120):
                    world.time = NOW + shift + skew
                    assert (await rendezvous.find(b, code, entries(volunteers), world)).peer == a.id

    run(go())


def test_two_hints_for_one_code_stop_the_meeting(tmp_path):
    async def go():
        volunteers = ring()
        async with two_peers(tmp_path) as (a, b), World(volunteers).running() as world:
            async with rendezvous.showing(a, entries(volunteers), 300, world) as code:
                holder = next(v for v in volunteers if v.held)
                other = f"peerdrop://v2/{'cd' * 32}?m=push&a=1.2.3.4:4000"
                holder.wrong = {"type": "x-rendezvous_hint", "hint": other, "seconds": 9}
                with pytest.raises(ValueError, match="two devices"):
                    await rendezvous.find(b, code, entries(volunteers), world)
                # No share was sent to anybody, so all three guesses are left.
                assert not list((tmp_path / "b").glob("codes/tried-*"))
                assert a.codes._read(f"slot-{code.slot}")["guesses"] == 0

    run(go())


def test_a_hint_that_leads_into_a_network_at_home_is_refused(tmp_path):
    async def go():
        code = parse("1-2-3-able-able-able", ring=True)
        for ways, names in (
            ("a=1.2.3.4:1&a=192.168.1.4:1", {}),
            ("r=https://relay.example/", {"relay.example": "192.168.1.4"}),
            ("r=https://relay.example/", {}),
        ):
            hint = f"peerdrop://v2/{'cd' * 32}?m=push&{ways}"
            volunteers = ring(wrong={"type": "x-rendezvous_hint", "hint": hint, "seconds": 9})
            async with two_peers(tmp_path / ways[0] / str(len(names))) as (_, b), World(volunteers).running() as world:
                world.names |= names
                with pytest.raises(ValueError, match="not public"):
                    await rendezvous.find(b, code, entries(volunteers), world)

    run(go())


def test_a_meeting_checks_each_relay_name_once_even_on_retry(tmp_path):
    async def go():
        endpoint = SimpleNamespace(id=lambda: SimpleNamespace(to_bytes=lambda: bytes(32)))
        peer = Peer(endpoint, Store(tmp_path))
        peer.throwaway = secrets.token_bytes(32)
        code = parse("1-2-3-able-able-able", ring=True)
        ways = "r=https://relay.example/&r=https://RELAY.example.:7443/"
        hint = f"peerdrop://v2/{'cd' * 32}?m=push&{ways}"
        volunteers = ring(1, wrong={"type": "x-rendezvous_hint", "hint": hint, "seconds": 9})
        async with World(volunteers).running() as world:
            world.names["relay.example"] = "1.2.3.4"
            await rendezvous.find(peer, code, entries(volunteers), world)
            del world.names["relay.example"]
            await rendezvous.find(peer, code, entries(volunteers), world)
            assert world.asked.count("relay.example") == 1

    run(go())


def test_a_third_device_finds_the_meeting_crowded(tmp_path):
    async def go():
        volunteers = ring()
        async with two_peers(tmp_path) as (a, b), World(volunteers).running() as world:
            c = await Peer.open(tmp_path / "c", throwaway=secrets.token_bytes(32))
            async with rendezvous.showing(a, entries(volunteers), 300, world) as code:
                for _ in range(2):  # the same caller may ask again
                    await rendezvous.find(b, code, entries(volunteers), world)
                with pytest.raises(Lost, match="already asked for"):
                    await rendezvous.find(c, code, entries(volunteers), world)
            await c.endpoint.close()

    run(go())


def test_a_locator_that_is_taken_gives_a_new_code_and_three_at_most(tmp_path):
    async def go():
        volunteers = ring()
        async with two_peers(tmp_path) as (a, _), World(volunteers).running() as world:
            first = []

            def taken_once(self, said, answer=Volunteer.answer):
                if said["type"].endswith("register") and first in ([], [said["locator"]]):
                    first[:] = [said["locator"]]
                    return {"type": "x-rendezvous_refused", "reason": "taken"}
                return answer(self, said)

            with pytest.MonkeyPatch.context() as patch:
                patch.setattr(Volunteer, "answer", taken_once)
                async with rendezvous.showing(a, entries(volunteers), 300, world) as code:
                    assert code.locator != first[0]
            for v in volunteers:
                v.heard, v.wrong = [], {"type": "x-rendezvous_refused", "reason": "taken"}
            with pytest.raises(Lost):
                async with rendezvous.showing(a, entries(volunteers), 300, world):
                    pass
            assert len({said["locator"] for v in volunteers for said in v.heard}) == 3

    run(go())


def test_the_hint_moves_to_the_volunteers_of_the_next_bucket(tmp_path):
    async def go():
        volunteers = ring()
        async with two_peers(tmp_path) as (a, b), World(volunteers).running() as world:
            for v in volunteers:
                v.clock = world.now
            slept = asyncio.Event()

            async def sleep(seconds):
                if slept.is_set():
                    await asyncio.Event().wait()
                world.time += seconds - 1  # this clock lags behind the one that sleeps
                slept.set()

            world.sleep = sleep
            async with rendezvous.showing(a, entries(volunteers), 400, world) as code:
                bucket = NOW // 600 + 1
                keys = {v.key: v for v in volunteers}
                next_ones = [keys[key] for key in rules.ranking(keys, code.locator, bucket)[:3]]
                async with asyncio.timeout(10):
                    while not all(v.held for v in next_ones):
                        await asyncio.sleep(0.01)
                # Never beyond the end of the code.
                assert {held["until"] for v in volunteers for held in v.held.values()} == {NOW + 400}
                assert (await rendezvous.find(b, code, entries(volunteers), world)).peer == a.id

    run(go())


@pytest.mark.parametrize("policy", ["local_only", "private_only"])
def test_a_policy_without_public_lookup_asks_nobody(tmp_path, policy):
    async def go():
        volunteers = ring()
        async with two_peers(tmp_path) as (a, b), World(volunteers).running() as world:
            a.route_policy = b.route_policy = policy
            with pytest.raises(ValueError, match="policy"):
                async with rendezvous.showing(a, entries(volunteers), 300, world):
                    pass
            with pytest.raises(ValueError, match="policy"):
                await rendezvous.find(b, parse("1-2-3-able-able-able", ring=True), entries(volunteers), world)
            assert world.asked == []

    run(go())


def test_a_peer_with_its_usual_key_asks_nobody(tmp_path):
    async def go():
        world = World(ring())
        peer = await Peer.open(tmp_path)
        with pytest.raises(ValueError, match="throwaway"):
            await rendezvous.find(peer, parse("1-2-3-able-able-able", ring=True), entries(ring()), world)
        assert world.asked == []
        await peer.endpoint.close()

    run(go())


def test_only_entries_with_the_role_are_asked(tmp_path):
    async def go():
        volunteers = ring()
        world = World(volunteers)
        peer = await Peer.open(tmp_path, throwaway=secrets.token_bytes(32))
        with pytest.raises(Lost):
            code = parse("1-2-3-able-able-able", ring=True)
            await rendezvous.find(peer, code, [v.entry(["relay"]) for v in volunteers], world)
        assert world.asked == []
        await peer.endpoint.close()

    run(go())


def test_a_code_for_the_ring_has_three_guesses_also_after_a_restart(tmp_path):
    code = Codes(tmp_path).open(capability.X_SHORT_CODE, 60, ring=True)
    assert code.locator is not None
    assert code.locator.endswith(f"-{code.slot}") and code.text.startswith(f"{code.locator}-")
    for left in (True, True, True, False):
        assert bool(Codes(tmp_path).admit(code.slot)) == left


# --- the directory of a group ---


@pytest.mark.parametrize("address", ["5.6.9.1", "192.168.1.4"])
def test_a_group_meets_at_its_directory_and_asks_no_volunteer(tmp_path, address):
    """Also at an address that is not public: a person entered it. The volunteers could be reached."""

    async def go():
        there, chosen = directory(address=address)
        volunteers = ring()
        async with two_peers(tmp_path) as (a, b), World([there, *volunteers]).running() as world:
            async with rendezvous.showing(a, chosen, 300, world) as code:
                link = await rendezvous.find(b, code, chosen, world)
                out = await push(b, link, text="hi", code=code)
                assert out["items"][0]["status"] == "saved"
            assert [said["type"].removeprefix("x-rendezvous_") for said in there.heard] == [
                "register", "lookup", "release",
            ]  # fmt: skip
            assert all(said["access"] == ACCESS for said in there.heard)
            assert {*world.asked} == {there.name, there.address}
            assert not any(v.heard for v in volunteers)

    run(go())


def test_a_code_of_the_ring_never_goes_to_the_directory(tmp_path):
    async def go():
        there, _ = directory()
        volunteers = ring()
        async with two_peers(tmp_path) as (a, b), World([there, *volunteers]).running() as world:
            async with rendezvous.showing(a, entries(volunteers), 300, world) as code:
                assert (await rendezvous.find(b, code, entries(volunteers), world)).peer == a.id
            assert not there.heard and there.name not in world.asked
            assert all("access" not in said for v in volunteers for said in v.heard)

    run(go())


def test_who_lost_the_token_hears_so_and_nobody_else_is_asked(tmp_path):
    async def go():
        there, chosen = directory()
        old = rendezvous.Directory(chosen.url, "05" * 32)
        volunteers = ring()
        async with two_peers(tmp_path) as (a, b), World([there, *volunteers]).running() as world:
            async with rendezvous.showing(a, chosen, 300, world) as code:
                with pytest.raises(ValueError, match="refused the access token") as refused:
                    await rendezvous.find(b, code, old, world)
                assert "05" * 32 not in str(refused.value)
                assert next(iter(there.held.values()))["caller"] is None
            with pytest.raises(ValueError, match="refused the access token"):
                async with rendezvous.showing(a, old, 300, world):
                    pass
            assert not any(v.heard for v in volunteers)

    run(go())


@pytest.mark.parametrize("wrong", ["lost", "redirect", "long", {"type": "x-rendezvous_refused", "reason": "busy"}])
def test_a_directory_that_is_no_help_ends_the_meeting(listener, wrong):
    async def go():
        there, chosen = directory(wrong)
        volunteers = ring()
        lost = [there.address] if wrong == "lost" else []
        async with World([there, *volunteers], lost=lost).running() as world:
            why = "is busy" if isinstance(wrong, dict) else "did not answer"
            with pytest.raises(Lost, match=why):
                async with rendezvous.showing(listener, chosen, 300, world):
                    pass
            with pytest.raises(Lost, match=why):
                await rendezvous.find(listener, parse("1-2-3-able-able-able", ring=True), chosen, world)
            assert {*world.asked} == {there.name, there.address}
            assert not any(v.heard for v in volunteers)

    run(go())


@pytest.mark.parametrize(
    ("last", "error", "message"), [("taken", Lost, "taken"), ("denied", ValueError, "refused"), ("busy", Lost, "busy")]
)
def test_a_directory_reports_the_last_registration_after_a_collision(listener, last, error, message):
    async def go():
        there, chosen = directory()
        reasons = iter(("taken", last, last))
        answer = there.answer

        def refuse(message):
            if message["type"] == "x-rendezvous_register":
                return {"type": "x-rendezvous_refused", "reason": next(reasons)}
            return answer(message)

        there.answer = refuse
        async with World([there]).running() as world:
            with pytest.raises(error, match=message):
                async with rendezvous.showing(listener, chosen, 300, world):
                    pytest.fail("showed a code after refusal")
            assert sum(m["type"] == "x-rendezvous_register" for m in there.heard) == (3 if last == "taken" else 2)

    run(go())


def test_a_failed_directory_renewal_ends_only_that_code(listener):
    async def go():
        there, chosen = directory()
        other = listener.codes.open(capability.X_SHORT_CODE, 600)
        async with World([there]).running() as world:

            async def rotate(seconds):
                world.time += seconds
                there.access = "05" * 32

            world.sleep = rotate
            async with asyncio.timeout(10):
                with pytest.raises(ValueError, match="refused the access token"):
                    async with rendezvous.showing(listener, chosen, 600, world) as code:
                        await asyncio.Event().wait()
            assert listener.codes.admit(code.slot) is None
            assert listener.codes.admit(other.slot) is not None

    run(go())


def test_an_unknown_or_crowded_code_at_a_directory(tmp_path):
    async def go():
        there, chosen = directory()
        async with two_peers(tmp_path) as (a, b), World([there]).running() as world:
            with pytest.raises(Lost, match="knows no such code"):
                await rendezvous.find(b, parse("1-2-3-able-able-able", ring=True), chosen, world)
            async with rendezvous.showing(a, chosen, 300, world) as code:
                await rendezvous.find(b, code, chosen, world)
                with pytest.raises(Lost, match="already asked for"):
                    await rendezvous.find(a, code, chosen, world)  # another member

    run(go())


@pytest.mark.parametrize("case", ALL["directory"]["policies"], ids=lambda case: f"{case['policy']}-{case['dns']}")
def test_a_policy_is_checked_before_anything_is_sent(tmp_path, case):
    """This peer has no DNS server of its own. Where a policy allows it, the same counts are not 0."""
    if case["dns"]:
        pytest.skip("this peer has no DNS server on a list of its own")

    async def go():
        there, by_name = directory()
        by_address = rendezvous.Directory(f"https://{there.address}/", ACCESS)
        code = parse("1-2-3-able-able-able", ring=True)
        volunteers = ring()
        async with two_peers(tmp_path) as (a, b), World([there, *volunteers]).running() as world:
            a.route_policy = b.route_policy = case["policy"]
            for where, allowed in (
                (entries(volunteers), case["volunteers"]),
                (by_name, case["by_name"]),
                (by_address, case["by_address"]),
            ):
                for side in ("show", "find"):
                    world.asked.clear()
                    there.heard.clear()
                    try:
                        if side == "find":
                            await rendezvous.find(b, code, where, world)
                        async with rendezvous.showing(a, where, 300, world):
                            pass
                    except ValueError as refused:
                        assert not allowed and "policy" in str(refused)
                    except Lost:
                        assert allowed
                    if allowed:
                        assert world.asked
                        assert bool(there.heard) == isinstance(where, rendezvous.Directory)
                    else:
                        assert world.asked == [] == there.heard
                    if where is by_address:
                        assert there.name not in world.asked

    run(go())


def test_a_relay_in_a_hint_of_a_directory_is_never_looked_up(tmp_path):
    """This peer has no relay, so it may use none."""

    async def go():
        for ways, left in (
            ("r=https://home.example/&a=1.2.3.4:4000", ["1.2.3.4:4000"]),
            ("r=https://home.example/", None),
        ):
            said = {"type": "x-rendezvous_hint", "hint": f"peerdrop://v2/{'03' * 32}?m=push&{ways}", "seconds": 9}
            there, chosen = directory(said)
            async with two_peers(tmp_path / str(bool(left))) as (_, b), World([there]).running() as world:
                finding = rendezvous.find(b, parse("1-2-3-able-able-able", ring=True), chosen, world)
                if left:
                    link = await finding
                    assert (link.relays, link.addrs) == ([], left)
                else:
                    with pytest.raises(ValueError, match="no way"):
                        await finding
                assert "home.example" not in world.asked

    run(go())
