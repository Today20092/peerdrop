"""A recipient gives a permission to use a holder and takes it back (§11.11), between two peers that only
this device can reach."""

import asyncio
from contextlib import asynccontextmanager

import pytest
from iroh import iroh_ffi as iroh

from peerdrop_py import rules
from peerdrop_py.peer import Peer
from peerdrop_py.v2 import hold, holding, persistent
from peerdrop_py.v2.holding import Choice, Holding
from peerdrop_py.v2.negotiated import Unsupported
from peerdrop_py.v2.trust import Trust

DAY = 86_400_000
SEED = bytes([1]) * 32
R, S, OTHER, H, H2 = (hold._public(bytes([n]) * 32) for n in (1, 2, 3, 4, 5))
GIB = 2**30


@pytest.fixture(autouse=True)
def loopback(monkeypatch):
    """Nothing here listens where another device could reach it."""
    options = iroh.EndpointOptions

    def bound(**given):
        given["bind_addr"] = given["bind_addr"].replace("0.0.0.0", "127.0.0.1")
        return options(**given)

    monkeypatch.setattr(iroh, "EndpointOptions", bound)


@asynccontextmanager
async def device(home, holding=True):
    peer = await Peer.open(home, True)
    peer.holding = holding
    met = asyncio.Queue()

    async def connected(session, first):
        met.put_nowait(session)
        await session.run(first)

    peer.connected = connected
    serving = asyncio.create_task(peer.serve())
    try:
        yield peer, met
    finally:
        serving.cancel()
        await peer.endpoint.close()


async def meet(one, other):
    """The session of `one`, which connects, and that of `other`."""
    (dialling, _), (listening, met) = one, other
    addrs = [listening.endpoint.bound_sockets()[0]]
    ours = await persistent.connect(dialling, rules.Link(listening.id, "push", [], addrs, None))
    return ours, await met.get()


def pair(peer, other):
    peer.trust.pin(other.id, [], "a phone")


def run(coroutine):
    return asyncio.run(asyncio.wait_for(coroutine, 60))


def holders(sender, recipient):
    return [p.holder for p in sender.holds.usable(recipient.id)]


@pytest.mark.parametrize("recipient_connects", [True, False])
def test_a_permission_is_given_and_taken_back(tmp_path, recipient_connects):
    async def go():
        async with device(tmp_path / "r") as r, device(tmp_path / "s") as s:
            recipient, sender = r[0], s[0]
            if recipient_connects:
                at_r, at_s = await meet(r, s)
            else:
                at_s, at_r = await meet(s, r)
            assert await at_r.settle_holding()
            assert holders(sender, recipient) == []
            recipient.holds.choose(recipient.id, sender.id, Choice((H,), True, GIB))
            assert not await at_r.settle_holding()  # nobody that this sender knows
            assert not (tmp_path / "s/holding").exists()
            pair(sender, recipient)
            assert await at_r.settle_holding()
            assert holders(sender, recipient) == [H, "any"]
            given = sender.holds.usable(recipient.id)
            assert await at_r.settle_holding()
            assert sender.holds.usable(recipient.id) == given
            recipient.holds.choose(recipient.id, sender.id, Choice((H,), False, GIB))
            assert [recipient.holds.is_permitted(p.permission_id, H) for p in given] == [True, False]
            assert await at_r.settle_holding()
            assert holders(sender, recipient) == [H]
            recipient.holds.choose(recipient.id, sender.id, None)
            assert await at_r.settle_holding()
            assert holders(sender, recipient) == []
            await (at_r if recipient_connects else at_s).end()

    run(go())


def test_a_peer_without_the_experiment_sees_none_of_it(tmp_path):
    async def go():
        async with device(tmp_path / "r") as r, device(tmp_path / "s", False) as s:
            pair(s[0], r[0])
            r[0].holds.choose(r[0].id, s[0].id, Choice((H,), False, GIB))
            ours, _ = await meet(r, s)
            with pytest.raises(Unsupported):
                await ours.settle_holding()
            # Sent all the same, it is malformed.
            async with ours._operation() as control:
                await control.say({"type": "x-peerdrop-hold", "op": "revoke", "permission_id": "a"})
                with pytest.raises(rules.Lost):
                    await control.hear(10)
            assert not (tmp_path / "s/holding").exists()
            await ours.end()

    run(go())


def test_any_is_left_out_under_another_policy_than_auto(tmp_path):
    kept = Holding(tmp_path)
    kept.choose(R, S, Choice((H,), True, GIB))
    assert [p.holder for p in heard(kept, findable=False)] == [H]
    assert [p.holder for p in heard(kept)] == [H, "any"]
    assert [p.holder for p in heard(kept, findable=False)] == [H]


def heard(kept, sender=S, now=None, findable=True):
    requests = kept.due(SEED, R, sender, findable, now)
    return [hold.read_permission(r["permission"], R) for r in requests if r["op"] == "allow"]


def taken_back(kept, sender=S):
    return len([r for r in kept.due(SEED, R, sender, True) if r["op"] == "revoke"])


class Counting(Holding):
    """Dies at its write number `dies_at` of a record that starts with `at`, before or after it."""

    writes, dies_at, at, after = 0, 0, "", False

    def _write(self, name, record):
        self.writes += name.startswith(self.at)
        dies = self.writes == self.dies_at and name.startswith(self.at)
        if dies and not self.after:
            raise KeyboardInterrupt
        super()._write(name, record)
        if dies:
            raise KeyboardInterrupt


ALL = Choice((H, H2), True, GIB)
ACTS = {
    "S off": (lambda k, now: k.choose(R, S, None), 6, 0),
    "any off": (lambda k, now: k.choose(R, S, ALL._replace(any=False)), 2, 0),
    "one holder off": (lambda k, now: k.choose(R, S, ALL._replace(holders=(H2,))), 2, 0),
    "S unpaired": (lambda k, now: k.end_trust(S), 6, 0),
    "H unpaired": (lambda k, now: k.end_trust(H), 2, 2),
    "smaller": (lambda k, now: k.choose(R, S, ALL._replace(max_sealed_bytes=GIB - 1)), 6, 0),
    "an earlier end": (lambda k, now: k.choose(R, S, ALL._replace(ends_ms=now + 60 * DAY)), 3, 0),
}


@pytest.mark.parametrize("name", ACTS)
def test_each_act_ends_every_live_permission_in_its_row(tmp_path, name):
    act, ours, others = ACTS[name]
    now = holding.now_ms()
    kept = Holding(tmp_path)
    for sender in (S, OTHER):  # each with two live permissions for each of three holders
        kept.choose(R, sender, ALL)
        assert len(heard(kept, sender, now - 50 * DAY)) == len(heard(kept, sender, now)) == 3
    kept = Counting(tmp_path)
    act(kept, now)
    assert kept.writes == 1  # one stored step
    kept = Holding(tmp_path)
    assert (taken_back(kept), taken_back(kept, OTHER)) == (ours, others)


def test_it_signs_again_only_after_half_of_the_time(tmp_path):
    kept, start = Holding(tmp_path), holding.now_ms()
    kept.choose(R, S, Choice((H,), False, GIB))
    first = heard(kept, now=start)
    assert first[0].expires_at_ms == start + 90 * DAY
    assert heard(kept, now=start + 45 * DAY) == first
    second = heard(kept, now=start + 45 * DAY + 1)
    assert second != first and second[0].holder == H
    # Never past the end that the person set.
    ends = start + DAY
    kept.choose(R, S, Choice((H,), False, GIB, ends))
    last = heard(kept, now=start + 1)
    assert last[0].expires_at_ms == ends
    assert heard(kept, now=ends - 1) == last
    assert heard(kept, now=ends) == []


def test_a_later_end_is_signed_at_once(tmp_path):
    kept, now = Holding(tmp_path), holding.now_ms()
    kept.choose(R, S, Choice((H,), False, GIB, now + 2 * DAY))
    assert heard(kept, now=now)[0].expires_at_ms == now + 2 * DAY
    kept.choose(R, S, Choice((H,), False, GIB))
    assert heard(kept, now=now)[0].expires_at_ms == now + 90 * DAY


def test_a_renewal_leaves_the_older_ones_valid(tmp_path):
    kept, start = Holding(tmp_path), holding.now_ms()
    ids = []
    for size, day in ((1, 0), (2, 1), (2, 47)):
        kept.choose(R, S, Choice((H,), False, size))
        ids += [p.permission_id for p in heard(kept, now=start + day * DAY)]
    assert len(set(ids)) == 3 and all(kept.is_permitted(id, H) for id in ids)


@pytest.mark.parametrize(
    "bad",
    [
        Choice((H,), False, 0),
        Choice((H,), False, 2**53),
        Choice((H,), False, GIB, -1),
        Choice((R,), False, GIB),
        Choice((S,), False, GIB),
        Choice(("any",), False, GIB),
        Choice(tuple(hold._public(bytes([n]) * 32) for n in range(10, 26)), False, GIB),
    ],
)
def test_a_choice_that_no_permission_could_say_changes_nothing(tmp_path, bad):
    kept = Holding(tmp_path)
    kept.choose(R, S, Choice((H,), False, GIB))
    given = heard(kept)
    with pytest.raises(hold.Invalid):
        kept.choose(R, S, bad)
    assert heard(kept) == given and kept.is_permitted(given[0].permission_id, H)


@pytest.mark.parametrize("after", [False, True])
@pytest.mark.parametrize("name", ["given", "from"])
def test_a_process_may_die_at_every_write(tmp_path, name, after):
    """Each act runs again after it was cut, as the two do when they meet again."""
    r, s = tmp_path / "r", tmp_path / "s"
    deaths = 0

    def settle(kept, sender_kept):
        for request in kept.due(SEED, R, S, True):
            assert kept.settled(request, sender_kept.answer(request, S, R, True))

    for nth in range(1, 6):
        for choice in (Choice((H,), False, GIB), None):
            kept, sender_kept = Counting(r), Counting(s)
            for one in (kept, sender_kept):
                one.dies_at, one.at, one.after = nth, name, after
            try:
                kept.choose(R, S, choice)
                settle(kept, sender_kept)
            except KeyboardInterrupt:
                deaths += 1
                if choice:  # whatever the sender has, the recipient knows
                    assert all(Holding(r).is_permitted(p.permission_id, H) for p in Holding(s).usable(R))
                Holding(r).choose(R, S, choice)
                settle(Holding(r), Holding(s))
            assert len(Holding(s).usable(R)) == bool(choice)
    assert deaths >= 2


def test_a_record_that_cannot_be_read_does_not_stop_unpairing(tmp_path):
    trust, kept = Trust(tmp_path), Holding(tmp_path)
    trust.pin(S, [], "a phone")
    kept._write(f"from-{S}", {})
    (kept.folder / "given.json").write_text("{")
    with pytest.raises(ValueError):
        trust.unpair(S)
    assert trust.revoked(S) and not (kept.folder / f"from-{S}.json").exists()


def test_an_unpaired_peer_is_refused(tmp_path):
    kept = Holding(tmp_path)
    kept.choose(R, S, Choice((), True, GIB))
    id = heard(kept)[0].permission_id
    assert kept.is_permitted(id, H, lambda peer: peer == H2)
    assert not kept.is_permitted(id, H, lambda peer: peer == H)
    assert not kept.is_permitted(id, H, lambda peer: peer == S)
    kept.choose(R, S, Choice((H,), False, GIB))
    assert not kept.is_permitted(heard(kept)[0].permission_id, H2)


def test_a_size_raised_again_and_again_always_fits_the_sender(tmp_path):
    recipient, sender = Holding(tmp_path / "r"), Holding(tmp_path / "s")
    many = tuple(hold._public(bytes([n]) * 32) for n in range(10, 25))
    for size in range(1, 6):
        recipient.choose(R, S, Choice(many, True, size))
        for request in recipient.due(SEED, R, S, True):
            assert recipient.settled(request, sender.answer(request, S, R, True))
        usable = sender.usable(R)
        assert len([p for p in usable if p.max_sealed_bytes == size]) == 16
        assert len(usable) == min(size * 16, holding.ROOM)


@pytest.mark.parametrize("known", [False, True])
def test_a_stranger_that_only_takes_back_loses_its_session(tmp_path, known):
    async def go():
        async with device(tmp_path / "r") as r, device(tmp_path / "s") as s:
            if known:
                pair(s[0], r[0])
            ours, theirs = await meet(r, s)
            for n in range(persistent.REFUSED):
                async with ours._operation() as control:
                    await control.say({"type": "x-peerdrop-hold", "op": "revoke", "permission_id": f"p-{n}"})
                    assert (await control.hear(10))["state"] == "revoked"
            await asyncio.sleep(0.2)
            assert theirs._ending.is_set() == (not known)
            await ours.end()

    run(go())


def test_a_sender_keeps_only_so_many(tmp_path):
    kept, now = Holding(tmp_path), holding.now_ms()

    def allow(n):
        permission = hold.Permission(f"p-{n}", R, S, H, 1, now, now + DAY)
        return kept.answer({"op": "allow", "permission": hold.sign_permission(SEED, permission)}, S, R, True, now)

    def revoke(n):
        return kept.answer({"op": "revoke", "permission_id": f"p-{n}"}, S, R, True, now)

    assert {allow(n)["state"] for n in range(holding.ROOM)} == {"stored"}
    assert allow(99)["state"] == "denied"
    revoke(0)
    assert allow(99)["state"] == "stored"
    for n in range(holding.REMEMBERED + 5):
        revoke(n)
    record = kept._read(f"from-{R}")
    assert record and len(record["revoked"]) == holding.REMEMBERED
