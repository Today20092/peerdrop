"""Meeting by spoken code (§11.2): the shared vectors, who gets in, and what a stranger can learn."""

import asyncio
import json
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest
from blake3 import blake3
from peerdrop_py import nearby, rules
from peerdrop_py.rules import Malformed
from peerdrop_py.v2 import capability, frames, hello, meet, messages, pake, persistent
from peerdrop_py.v2.code import WORDS, Code, Codes, parse
from peerdrop_py.v2.negotiated import Negotiated, greet
from peerdrop_py.v2.send import push
from peerdrop_py.v2.session import Control
from peerdrop_kit.script import on_the_lan
from test_fixtures import FOLDER, cases
from test_peer import Pair, run

ALL = json.loads((FOLDER / "spake2-v2.json").read_text("utf-8"))
FOR = capability.X_SHORT_CODE
OURS = hello.frame_limits(hello.OURS)
BASE = bytes.fromhex("58" + "66" * 31)  # a good point


def unhex(case, *names):
    return [bytes.fromhex(case[n]) for n in names]


# --- the vectors ---


def test_key_schedule_of_rfc_9382():
    for case in ALL["rfc9382"]["cases"]:
        parts = unhex(case, "share_a", "share_b", "k", "w")
        got = pake.schedule(case["a"].encode(), case["b"].encode(), *parts, b"")
        assert list(got) == unhex(case, "ke", "confirm_a", "confirm_b")


def test_points_of_rfc_9588():
    reduced = pake.curve.crypto_core_ed25519_scalar_reduce
    for case in ALL["rfc9588"]["cases"]:
        w, x, y = (reduced(v + bytes(32)) for v in unhex(case, "w", "x", "y"))
        a, b = pake.Exchange(True, w, x), pake.Exchange(False, w, y)
        assert [a.share, b.share] == unhex(case, "share_a", "share_b")
        assert a._shared(b.share) == b._shared(a.share) == bytes.fromhex(case["k"])


@cases(ALL["meetings"]["cases"])
def test_meetings(case):
    w = pake.password(case["extension"], case["code"])
    assert w[::-1].hex() == case["w_big_endian"]
    x, y = unhex(case, "x_little_endian", "y_little_endian")
    a, b = pake.Exchange(True, w, x), pake.Exchange(False, w, y)
    assert [a.share, b.share] == unhex(case, "share_a", "share_b")
    ids = case["initiator"], case["acceptor"]
    a, b = a.finish(b.share, *ids), b.finish(a.share, *ids)
    assert a and b
    assert [a.proof, b.proof] == unhex(case, "confirm_a", "confirm_b")
    assert a.confirm(b.proof) == b.confirm(a.proof) == case["number"]
    assert a.confirm(a.proof) is None


def test_bad_points():
    exchange = pake.Exchange(True, pake.password(FOR, "x"))
    for case in ALL["bad_shares"]["cases"]:
        assert exchange.finish(bytes.fromhex(case["share"]), "a", "b") is None, case["name"]
    case = ALL["cancels"]
    w = pake.password(case["extension"], case["code"])
    from_a, from_b = unhex(case, "from_initiator", "from_acceptor")
    assert pake.Exchange(True, w).finish(from_b, "a", "b") is None
    assert pake.Exchange(False, w).finish(from_a, "a", "b") is None


@cases(ALL["numbers"]["cases"])
def test_numbers(case):
    ke = bytes.fromhex(case["ke"])
    assert pake.number(ke, case["one"], case["other"]) == case["number"]
    assert pake.number(ke, case["other"], case["one"]) == case["number"]


def test_codes_as_people_type_them():
    codes = ALL["codes"]
    assert blake3("\n".join(WORDS).encode()).hexdigest() == codes["words_blake3"]
    for case in codes["good"]:
        assert parse(case["typed"]) == Code(case["slot"], case["code"])
    for typed in codes["bad"]:
        with pytest.raises(ValueError):
            parse(typed)
    assert "able" not in repr(parse("1-able-able-able"))


def test_messages():
    def read(message):
        return messages.decode(json.dumps(message).encode(), OURS)

    for case in ALL["messages"]["valid"]:
        assert read(case["message"])["type"] == case["message"]["type"]
    for case in ALL["messages"]["malformed"]:
        with pytest.raises(Malformed):
            read(case["message"])


# --- the records ---


def test_lockout_and_restarts(tmp_path, monkeypatch):
    # A slow disk must not spend the lifetime before the first admission.
    now = 1000.0
    monkeypatch.setattr("peerdrop_py.v2.code.time", SimpleNamespace(time=lambda: now))
    burnt = Codes(tmp_path).open(FOR, 60)
    assert all(Codes(tmp_path).admit(burnt.slot) for _ in range(3))
    assert Codes(tmp_path).admit(burnt.slot) is None
    used = Codes(tmp_path).open(FOR, 60)
    admitted = Codes(tmp_path).admit(used.slot)
    assert admitted
    assert admitted.password == pake.password(FOR, used.text)
    assert Codes(tmp_path).redeem(admitted) and not Codes(tmp_path).redeem(admitted)
    assert Codes(tmp_path).admit(used.slot) is None
    expired = Codes(tmp_path).open(FOR, 0)
    assert Codes(tmp_path).admit(expired.slot) is None
    late = Codes(tmp_path).open(FOR, 0.5)
    admitted = Codes(tmp_path).admit(late.slot)
    assert admitted
    now += 0.6
    assert not Codes(tmp_path).redeem(admitted)


def test_occupied_slots(tmp_path):
    codes, others = Codes(tmp_path), set(range(1, 1000)) - {7}
    assert codes.open(FOR, 60, others).slot == 7
    for _ in range(3):
        codes.admit(7)
    with pytest.raises(ValueError):
        codes.open(FOR, 60, others)


def test_a_code_that_ran_out_unused_keeps_no_password(tmp_path, monkeypatch):
    """Review for #169: `w` goes once no further exchange may start (§11.2, rule 5)."""
    now = 1000.0
    monkeypatch.setattr("peerdrop_py.v2.code.time", SimpleNamespace(time=lambda: now))
    code = Codes(tmp_path).open(FOR, 60)
    untried = Codes(tmp_path).open(FOR, 60)
    now += 61
    assert Codes(tmp_path).admit(code.slot) is None
    Codes(tmp_path).open(FOR, 60, {code.slot, untried.slot})  # which meets the record that nobody tried
    for slot in (code.slot, untried.slot):
        kept = json.loads((tmp_path / "codes" / f"slot-{slot}.json").read_text())
        still_there = kept["password"] is not None  # never in a failure message
        assert not still_there, "w outlives its code"


def test_a_joiner_stops(tmp_path):
    one, other = bytes(32), bytes(31) + b"\1"
    assert [Codes(tmp_path).may_try(one) for _ in range(4)] == [True, True, True, False]
    assert Codes(tmp_path).may_try(other)
    Codes(tmp_path).tried_enough(other)
    assert not Codes(tmp_path).may_try(other)


# --- over a connection ---


def without_a_token(peer):
    """A link that a stranger on this network might have."""
    return rules.Link(peer.id, "push", [], on_the_lan(peer.endpoint), None)


class Meeting(Pair):
    async def __aenter__(self):
        await super().__aenter__()

        async def yes(_):
            return True

        self.a.inbox, self.a.ask, self.a.short_code = self.home / "in", yes, True
        self.link = without_a_token(self.a)
        return self

    async def raw(self, *said):
        """What the listening peer answers a fresh connection that says this."""
        conn = await self.b._connect(self.link, frames.ALPN)
        control, heard = Control(await conn.open_bi()), []
        for message in said:
            await control.say(message)
            try:
                heard.append(await control.hear(10))
            except rules.Lost:
                heard.append(None)
                break
        control.drop()
        conn.close(0, b"")
        return heard


def test_one_transfer_by_code(tmp_path):
    async def go():
        async with Meeting(tmp_path) as p:
            code = p.a.codes.open(FOR, 60)
            wrong = parse(f"{code.slot}-able-able-able")
            out = await push(p.b, p.link, text="hi", code=wrong)
            assert out["declined"] == "unauthorized" and "number" not in out
            out = await push(p.b, p.link, text="hi", code=parse(code.text.upper().replace("-", " ")))
            assert [i["status"] for i in out["items"]] == ["saved"]
            met = next(e for e in p.events if e["event"] == "met")
            assert met["number"] == out["number"]
            p.b.codes.tried_enough = p.b.codes.may_try = lambda w: True
            again = await push(p.b, p.link, text="hi", code=code)
            assert again["declined"] == "unauthorized"
            assert (await push(p.b, p.link, text="hi"))["declined"] == "unauthorized"
            assert len(list((tmp_path / "in").iterdir())) == 1
            p.a.short_code = False
            off = await push(p.b, p.link, text="hi", code=code)
            assert FOR in off["error"]

    run(go())


def test_a_code_lets_a_kept_session_send_once(tmp_path):
    """Only the first offer of a session that met by code was invited (§11.2)."""

    async def go():
        async with Meeting(tmp_path) as p:
            code = p.a.codes.open(FOR, 60)
            w = await asyncio.to_thread(pake.password, FOR, code.text)
            conn = await p.b._connect(p.link, frames.ALPN)
            control = Control(await conn.open_bi())
            negotiated = await greet(conn, control, meet.greeting(hello.ours()))
            await meet.join(control, p.b.codes, p.b.id, negotiated.peer_id, code, w)
            control.greeted(negotiated)
            session = persistent.Session(p.b, conn, control, negotiated, True, takes=False)
            session.start()
            ends = []
            for _ in range(2):
                out = await session.push(text="hi")
                ends.append(out.get("declined") or out["items"][0]["status"])
            await session.end()
            assert ends == ["saved", "unauthorized"]

    run(go())


def test_a_code_lets_a_session_of_one_transfer_offer_once(tmp_path):
    """The same without `multi_transfer`, where the first offer was declined."""

    async def go():
        async with Meeting(tmp_path) as p:

            async def no(_):
                return False

            p.a.ask, p.a.contacts_only = no, True
            code = p.a.codes.open(FOR, 60)
            w = await asyncio.to_thread(pake.password, FOR, code.text)
            conn = await p.b._connect(p.link, frames.ALPN)
            control = Control(await conn.open_bi())
            ours = meet.greeting(hello.ours())
            ours["capabilities"] = [c for c in ours["capabilities"] if c != "multi_transfer"]
            negotiated = await greet(conn, control, ours)
            await meet.join(control, p.b.codes, p.b.id, negotiated.peer_id, code, w)
            reasons = []
            for name in ("one", "two", "three"):
                items = [{"id": "1", "kind": "dir", "path": name}]
                await control.say({"type": "offer", "transfer_id": name, "items": items})
                reasons.append((await control.hear(10))["reason"])
            assert reasons == ["user_declined", "unauthorized", "unauthorized"]

    run(go())


def test_nobody_is_named_and_three_guesses_are_all(tmp_path):
    async def go():
        async with Meeting(tmp_path) as p:
            code = p.a.codes.open(FOR, 60)
            hi = meet.greeting(hello.ours())
            share = {"type": "x-pake-share", "slot": code.slot, "share": BASE.hex()}
            guess = {"type": "x-pake-confirm", "mac": "00" * 32}
            many = await asyncio.gather(*(p.raw(hi, share, guess) for _ in range(8)))
            kinds = [[m and m["type"] for m in heard] for heard in many]
            assert kinds.count(["hello", "x-pake-share", "decline"]) == 3, kinds
            labels = {"app", "app_version", "device_name", "device_kind"}
            assert not [m for heard in many for m in heard if m and labels & m.keys()]
            declined = await push(p.b, p.link, text="hi", code=code)
            assert declined["declined"] == "unauthorized"

    run(go())


def test_a_joiner_names_nobody(tmp_path):
    async def go():
        async with Meeting(tmp_path) as p:
            heard = []

            async def false_host(self, conn):
                control = Control(await conn.accept_bi())
                heard.append(await control.hear(10))
                await control.say(meet.greeting(hello.ours()))
                heard.append(await control.hear(10))
                await control.say({"type": "x-pake-share", "share": BASE.hex()})
                heard.append(await control.hear(10))
                await control.say({"type": "x-pake-confirm", "mac": "00" * 32})
                await conn.closed()

            with pytest.MonkeyPatch.context() as patch:
                patch.setattr("peerdrop_py.peer.receive_v2.serve", false_host)
                out = await push(p.b, p.link, text="hi", code=parse("1-able-able-able"))
            assert "broken protocol" in out["error"]
            assert [m["type"] for m in heard] == ["hello", "x-pake-share", "x-pake-confirm"]
            assert set(heard[0]) == {"type", "protocol", "capabilities", "limits", "route_policy", "challenge"}
            assert set(heard[1]) | set(heard[2]) == {"type", "slot", "share", "mac"}

    run(go())


def test_finding_a_slot(tmp_path):
    async def go():
        async with Meeting(tmp_path) as p:
            async with nearby.showing(p.a, 417):
                link = await nearby.find_slot(p.b.id, 417, 15)
                assert link.peer == p.a.id
                async with nearby.showing(p.b, 417):
                    with pytest.raises(ValueError, match="two devices"):
                        await nearby.find_slot("00" * 32, 417, 15)

    run(go())


def test_a_code_works_once_for_one_of_two_and_also_if_its_transfer_fails(tmp_path):
    """§11.2 rule 2 (#57): of two peers that know the code, one gets in; and a code that let a
    peer in is used, though the person then said no to what it sent."""
    from peerdrop_py.peer import Peer

    async def go():
        async with Meeting(tmp_path) as p:
            c = await Peer.open(tmp_path / "c")
            code = p.a.codes.open(FOR, 60)
            both = await asyncio.gather(*(push(x, p.link, text="hi", code=code) for x in (p.b, c)))
            ends = sorted(o.get("declined") or o["items"][0]["status"] for o in both)
            assert ends == ["saved", "unauthorized"]

            async def no(_):
                return False

            p.a.ask = no
            code = p.a.codes.open(FOR, 60)
            assert (await push(p.b, p.link, text="hi", code=code))["declined"] == "user_declined"
            assert (await push(c, p.link, text="hi", code=code))["declined"] == "unauthorized"
            assert len(list((tmp_path / "in").iterdir())) == 1
            await c.endpoint.close()

    run(go())


async def met_by_code(p, code, several=True):
    """A session of `p.b` that proved `code`, before anything else is said in it."""
    w = await asyncio.to_thread(pake.password, FOR, code.text)
    conn = await p.b._connect(p.link, frames.ALPN)
    control = Control(await conn.open_bi())
    ours = meet.greeting(hello.ours())
    if not several:
        ours["capabilities"] = [c for c in ours["capabilities"] if c != "multi_transfer"]
    negotiated = await greet(conn, control, ours)
    control.greeted(negotiated)
    number = await meet.join(control, p.b.codes, p.b.id, negotiated.peer_id, code, w)
    return conn, control, negotiated, number


@pytest.mark.parametrize("several", [True, False])
@pytest.mark.parametrize("who", ["stranger", "revoked"])
def test_a_code_invites_no_fetch(tmp_path, several, who):
    """Review for #169: a `fetch` is judged as if no code had been used, in both kinds of session,
    and the one offer that the code invites stays good (§11.2)."""

    async def go():
        async with Meeting(tmp_path) as p:
            p.a.shared = tmp_path / "private.txt"
            p.a.shared.write_text("private")
            if who == "revoked":
                p.a.trust.pin(p.b.id, [], "b")
                p.a.trust.unpair(p.b.id)
            conn, zero, negotiated, _ = await met_by_code(p, p.a.codes.open(FOR, 60), several)

            async def first_answer(message):
                control = zero
                if several:
                    control = Control(await conn.open_bi())
                    control.greeted(negotiated)
                await control.say(message)
                return await control.hear(10)

            fetched = await first_answer({"type": "fetch", "transfer_id": "one"})
            assert (fetched["type"], fetched.get("reason")) == ("decline", "unauthorized")
            items = [{"id": "1", "kind": "file", "path": "a", "size": 1}]
            offered = await first_answer({"type": "offer", "transfer_id": "two", "items": items})
            assert offered["type"] == "accept"
            conn.close(0, b"")

    run(go())


def test_a_held_offer_uses_the_invitation(tmp_path):
    """Even a declined private upload counts as the first offer (§11.2)."""

    async def go():
        peer = Mock(inbox=tmp_path, open_to=AsyncMock(return_value=False))
        peer.trust.paired.return_value = None
        # A file too large to accept even if invited, so nobody has to answer.
        limits = hello.OURS | {"max_file_bytes": 15}
        session = persistent.Session(peer, Mock(), None, SimpleNamespace(limits=limits), False, "met")
        items = [{"id": "0", "kind": "file", "path": "0", "size": 16}]
        for transfer in ("held", "ordinary"):
            offer = {"type": "offer", "transfer_id": transfer, "items": items}
            if transfer == "held":
                offer.update({"x-peerdrop-hold": "hold", "delivery_id": "upload"})
            control = Mock(hear=AsyncMock(return_value=offer), say=AsyncMock())
            await session._handle(control)
            control.say.assert_awaited_once_with({"type": "decline", "transfer_id": transfer, "reason": "unauthorized"})

    run(go())


def test_a_code_takes_no_token_away_from_a_fetch(tmp_path):
    async def go():
        async with Meeting(tmp_path) as p:
            (tmp_path / "share.txt").write_text("shared")
            token = p.a.issue("pull", tmp_path / "share.txt").token
            conn, control, negotiated, number = await met_by_code(p, p.a.codes.open(FOR, 60))
            session = persistent.Session(p.b, conn, control, negotiated, True, number)
            session.start()
            out = await session.fetch(tmp_path / "got", token)
            await session.end()
            assert [i["status"] for i in out["items"]] == ["saved"]

    run(go())


def test_a_code_invites_no_offer_from_the_device_that_showed_it(tmp_path, monkeypatch):
    """Only who typed the code was invited (§11.2)."""

    async def go():
        async with Meeting(tmp_path) as p:
            p.b.inbox, p.b.ask, p.b.contacts_only = tmp_path / "back", p.a.ask, True
            sessions, run_it = [], persistent.Session.run

            def seen(session, first=None):
                sessions.append(session)
                return run_it(session, first)

            monkeypatch.setattr(persistent.Session, "run", seen)
            conn, control, negotiated, number = await met_by_code(p, p.a.codes.open(FOR, 60))
            here = persistent.Session(p.b, conn, control, negotiated, True, number)
            here.start()
            async with asyncio.timeout(10):
                while len(sessions) < 2:
                    await asyncio.sleep(0.01)
            (there,) = (s for s in sessions if not s.initiator)
            assert (await there.push(text="hi"))["declined"] == "unauthorized"
            await here.end()
            assert not (tmp_path / "back").exists()

    run(go())


def test_a_bad_share_costs_no_guess_and_tells_nothing(tmp_path):
    """Review for #169: it is malformed for a slot with a code and for one without (§11.2)."""

    async def go():
        async with Meeting(tmp_path) as p:
            code = p.a.codes.open(FOR, 60)
            hi, other = meet.greeting(hello.ours()), code.slot % 999 + 1
            for case in ALL["bad_shares"]["cases"]:
                for slot in (code.slot, other):
                    heard = await p.raw(hi, {"type": "x-pake-share", "slot": slot, "share": case["share"]})
                    assert heard[1] is None, case["name"]
            out = await push(p.b, p.link, text="hi", code=code)
            assert [i["status"] for i in out["items"]] == ["saved"]

    run(go())


@pytest.mark.parametrize("size, fits", [(5000, True), (hello.OURS["max_control_bytes"] + 1, False)])
def test_the_exchange_has_the_frame_limit_of_both_hellos(tmp_path, size, fits):
    """Not the 4,096 bytes of a hello, and not those of a list (§11.2)."""

    async def go():
        async with Meeting(tmp_path) as p:
            offered = []

            async def host(self, conn):
                control = Control(await conn.accept_bi())
                theirs, ours = await control.hear(10), meet.greeting(hello.ours())
                await control.say(ours)
                control.greeted(Negotiated(p.b.id, ours, theirs))
                share = await control.hear(10)
                exchange = pake.Exchange(False, pake.password(FOR, code.text))
                finished = exchange.finish(bytes.fromhex(share["share"]), p.b.id, p.a.id)
                answer = {"type": "x-pake-share", "share": exchange.share.hex(), "pad": ""}
                answer["pad"] = "a" * (size - len(json.dumps(answer, separators=(",", ":"))))
                payload = json.dumps(answer, separators=(",", ":")).encode()
                assert len(payload) == size
                # Of a frame that is too long the length alone has to be enough.
                await control._send.write_all(size.to_bytes(4, "big") + (payload if fits else b""))
                assert finished
                offered.append(await control.hear(10))
                await control.say({"type": "x-pake-confirm", "mac": finished.proof.hex()})
                await conn.closed()

            code = parse("1-able-able-able")
            with pytest.MonkeyPatch.context() as patch:
                patch.setattr("peerdrop_py.peer.receive_v2.serve", host)
                sending = asyncio.create_task(push(p.b, p.link, text="hi", code=code))
                async with asyncio.timeout(10):
                    while not offered and not sending.done():
                        await asyncio.sleep(0.01)
                if fits:
                    assert offered[0]["type"] == "x-pake-confirm"
                    sending.cancel()
                    await asyncio.gather(sending, return_exceptions=True)
                else:
                    assert "broken protocol" in (await sending)["error"]

    run(go())


@pytest.mark.parametrize("several", [True, False])
def test_an_acceptor_reads_no_long_frame_in_the_exchange(tmp_path, several):
    async def go():
        async with Meeting(tmp_path) as p:
            code = p.a.codes.open(FOR, 60)
            conn = await p.b._connect(p.link, frames.ALPN)
            control = Control(await conn.open_bi())
            ours = meet.greeting(hello.ours())
            if not several:
                ours["capabilities"] = [c for c in ours["capabilities"] if c != "multi_transfer"]
            control.greeted(await greet(conn, control, ours))
            if not several:  # which may start with an offer, so only what follows is short
                await control.say({"type": "x-pake-share", "slot": code.slot, "share": BASE.hex()})
                assert (await control.hear(10))["type"] == "x-pake-share"
            await control._send.write_all((hello.OURS["max_control_bytes"] + 1).to_bytes(4, "big"))
            async with asyncio.timeout(5):
                await conn.closed()

    run(go())
