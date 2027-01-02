"""A sender asks a holder for room (§11.11): the limits and records of one holder, and sessions between
two peers that only this device can reach."""

import asyncio

import pytest
from test_v2_holding import DAY, H2, SEED, H, R, S, device, meet, pair, run

from peerdrop_py.v2 import hold, holding, room
from peerdrop_py.v2.room import Answer, Limits, PerDay, Placements, Room, Totals
from peerdrop_py.v2.trust import Trust

NOW = 1_800_000_000_000
YES = Answer("yes")


def peer_id(n):
    return hold._public(bytes([n]) * 32)


def permit(sender=S, holder="any", now=NOW, size=10_000):
    return hold.sign_permission(SEED, hold.Permission("p", R, sender, holder, size, now, now + 90 * DAY))


def reserve(sender=S, id="a", size=100, now=NOW, **other):
    fields = {"op": "reserve", "hold_id": id, "sender": sender, "recipient": R, "upload_id": "up"}
    more = {"sealed_bytes": size, "expires_at_ms": now + DAY, "permission": permit(sender, now=now)}
    return fields | more | other


def opened(home, strangers=None, known=(S,), size=10_000):
    trust = Trust(home)
    for id in known:
        trust.pin(id, [], id)
    kept = trust.room
    kept.open(Totals(size, 100, strangers))
    return kept


async def yes(request):
    return YES


async def answer(kept, request, address="192.0.2.1", now=NOW, decide=yes):
    reply, reserved = await kept.answer(request, H, request["sender"], address, decide, lambda: 2**60, lambda: now)
    assert reserved == bool(reply and (request["op"], reply["state"]) == ("reserve", "reserved")) or not reserved
    return reply and reply["state"]


def ask(kept, request, address="192.0.2.1", now=NOW, decide=yes):
    return asyncio.run(answer(kept, request, address, now, decide))


def test_strangers_have_two_places_for_one_address_and_eight_in_all(tmp_path):
    kept = opened(tmp_path, strangers=10_000)
    assert ask(kept, reserve(peer_id(10))) == "reserved"
    assert ask(kept, reserve(peer_id(10), "b"), "192.0.2.9") == "full"
    assert ask(kept, reserve(peer_id(11))) == "reserved"
    assert ask(kept, reserve(peer_id(12))) == "full"
    states = [ask(kept, reserve(peer_id(n)), room.RELAYED) for n in (13, 14, 15)]
    assert states == ["reserved", "reserved", "full"]
    assert [ask(kept, reserve(peer_id(n)), f"192.0.2.{n}") for n in range(16, 20)] == ["reserved"] * 4
    assert ask(kept, reserve(peer_id(20)), "192.0.2.20") == "full"
    # The person's own devices still have the rest of the room.
    assert {ask(kept, reserve(S, f"known-{n}")) for n in range(5)} == {"reserved"}
    assert ask(kept, reserve(peer_id(20)), "192.0.2.20", NOW + room.LASTS) == "reserved"


@pytest.mark.parametrize(("placements", "theirs"), [(1, 0), (2, 1), (5, 2)])
def test_strangers_have_at_most_half_of_the_placements(tmp_path, placements, theirs):
    kept = opened(tmp_path, strangers=10_000)
    kept.open(Totals(10_000, placements, 10_000))
    states = [ask(kept, reserve(peer_id(n)), f"192.0.2.{n}") for n in range(10, 20)]
    assert states.count("reserved") == theirs
    assert [ask(kept, reserve(S, f"known-{n}")) for n in range(10)].count("reserved") == placements - theirs


def limited(home, *, size=10_000, **limits):
    """A room for strangers with limits that no test reaches, but for those given."""
    kept = opened(home)
    most = Limits(placements=50, sender_placements=50, address_placements=50, unknown_placements=50)
    kept.open(Totals(size, 100, size, most._replace(**limits)))
    return kept


@pytest.mark.parametrize(
    ("limit", "address", "same"),
    [
        ("sender_bytes", "192.0.2.1", True),
        ("address_bytes", "192.0.2.1", False),
        ("address_bytes_per_day", "192.0.2.1", False),
        ("unknown_bytes", room.RELAYED, False),
        ("unknown_bytes_per_day", room.RELAYED, False),
    ],
)
def test_one_byte_over_any_limit_of_the_app_is_refused_and_leaves_nothing(tmp_path, limit, address, same):
    kept, second = limited(tmp_path, **{limit: 300}), peer_id(10 if same else 11)
    assert ask(kept, reserve(peer_id(10), size=200), address) == "reserved"
    assert ask(kept, reserve(second, "b", size=101), address) == "full"
    assert kept.taken(NOW) == (1, 200) and kept._day.days == {address: [NOW, 200]}
    assert ask(kept, reserve(second, "b", size=100), address) == "reserved"


@pytest.mark.parametrize(
    ("limit", "address", "same"),
    [
        ("placements", "192.0.2.1", False),
        ("sender_placements", "192.0.2.1", True),
        ("address_placements", "192.0.2.1", False),
        ("unknown_placements", room.RELAYED, False),
    ],
)
def test_one_placement_over_any_limit_of_the_app_is_refused(tmp_path, limit, address, same):
    kept = limited(tmp_path, **{limit: 3})
    states = [ask(kept, reserve(peer_id(10 if same else 10 + n), f"{n}"), address) for n in range(4)]
    assert states == ["reserved"] * 3 + ["full"]
    assert ask(kept, reserve(S)) == "reserved"  # whom the person knows


def test_a_stop_gives_no_bytes_of_the_day_back_and_a_repeat_takes_none(tmp_path):
    kept, one = limited(tmp_path, address_bytes_per_day=300), peer_id(10)
    for n in range(3):
        # As after a lost reply or a broken connection.
        assert {ask(kept, reserve(one, f"{n}"), now=NOW + n) for _ in range(5)} == {"reserved"}
        assert kept._day.days == {"192.0.2.1": [NOW, 100 * (n + 1)]}
        assert ask(kept, {"op": "stop", "hold_id": f"{n}", "sender": one}, now=NOW + n) == "stopped"
    assert kept.taken(NOW + 3) == (0, 0)
    assert ask(kept, reserve(one, "x"), now=NOW + 3) == "full"
    assert ask(kept, reserve(peer_id(11), "x"), now=NOW + DAY - 1) == "full"
    assert ask(kept, reserve(peer_id(11), "x"), "192.0.2.2") == "reserved"
    assert ask(kept, reserve(one, "x", now=NOW + DAY), now=NOW + DAY) == "reserved"


@pytest.mark.parametrize("limit", ["placements", "address_bytes_per_day"])
def test_of_two_strangers_at_once_one_gets_the_last_place_and_the_last_bytes_of_a_day(tmp_path, limit):
    async def go():
        kept, both, seen = limited(tmp_path, **{limit: 1 if limit == "placements" else 150}), asyncio.Event(), []

        async def later(request):
            seen.append(request)
            if len(seen) == 2:
                both.set()
            await both.wait()
            return YES

        states = await asyncio.gather(*(answer(kept, reserve(peer_id(n)), decide=later) for n in (10, 11)))
        assert sorted(states) == ["full", "reserved"]
        assert kept.taken(NOW) == (1, 100) and kept._day.days == {"192.0.2.1": [NOW, 100]}

    run(go())


def test_over_a_restart_the_limits_in_all_and_for_a_sender_hold(tmp_path):
    kept = limited(tmp_path, size=400, sender_bytes=200, address_bytes_per_day=200)
    assert ask(kept, reserve(peer_id(10), size=200)) == "reserved"
    assert ask(kept, reserve(peer_id(11), size=1)) == "full"
    again = Room(tmp_path)
    again.trust = kept.trust
    assert ask(again, reserve(peer_id(10), "b", size=1)) == "full"
    # The bytes of the day start again, as no address is on the disk.
    assert "192.0.2" not in (again.folder / "room.json").read_text("utf-8")
    assert ask(again, reserve(peer_id(11), size=200)) == "reserved"
    assert ask(again, reserve(peer_id(12), size=1), room.RELAYED) == "full"


def test_past_half_of_the_places_the_bytes_of_a_day_count_for_the_network(tmp_path):
    kept = limited(tmp_path, placements=4, address_bytes_per_day=300, spread_when_half_full=True)
    for n in range(1, 4):
        assert ask(kept, reserve(peer_id(10 + n)), f"192.0.2.{n}") == "reserved"
    assert ask(kept, reserve(peer_id(20)), "192.0.2.4") == "full"
    assert ask(kept, reserve(peer_id(20)), "192.0.3.4") == "reserved"


def test_a_full_table_of_days_keeps_the_address_with_the_most_bytes():
    day = PerDay()
    day.charge("busy", 1000, NOW)
    for n in range(room.ADDRESSES + 5):
        day.charge(f"other {n}", 1, NOW + 1)
    assert len(day.days) == room.ADDRESSES and day.days["busy"] == [NOW, 1000]
    day.charge("new", 1, NOW + DAY)  # one whose day is over goes first
    assert len(day.days) == room.ADDRESSES and "busy" not in day.days


def test_a_full_table_of_days_never_forgets_the_entry_of_all_unknown_addresses():
    day = PerDay()
    day.charge(room.RELAYED, 1, NOW)
    for n in range(room.ADDRESSES + 5):
        day.charge(f"other {n}", 2, NOW)
    assert len(day.days) == room.ADDRESSES and day.days[room.RELAYED] == [NOW, 1]


def test_a_clock_that_was_set_back_starts_another_day(tmp_path):
    kept = limited(tmp_path, address_bytes_per_day=100)
    asked = [(10, NOW), (11, NOW), (11, NOW - 1), (12, NOW - 1)]
    assert [ask(kept, reserve(peer_id(n)), now=at) for n, at in asked] == ["reserved", "full", "reserved", "full"]


def test_an_ipv4_address_in_an_ipv6_one_has_the_limits_of_the_ipv4_address(tmp_path):
    kept = limited(tmp_path, address_bytes=100)
    assert ask(kept, reserve(peer_id(10)), room.address_in("192.0.2.1:1")) == "reserved"
    assert ask(kept, reserve(peer_id(11)), room.address_in("[::ffff:192.0.2.1]:1")) == "full"


def test_a_bad_signature_over_a_limit_of_the_app_is_not_read(tmp_path):
    kept = limited(tmp_path, address_bytes=100)
    bad = reserve(peer_id(11))
    bad["permission"] = bad["permission"] | {"sig": "0" * 128}
    assert ask(kept, bad) == "denied"
    assert ask(kept, reserve(peer_id(10))) == "reserved"
    assert ask(kept, bad) == "full"


def test_old_and_new_readers_share_the_same_room_totals(tmp_path):
    kept = limited(tmp_path, sender_bytes=300)
    record = kept._read("room")
    # The previous reader passes exactly these fields to its Totals constructor.
    assert record["totals"] == {"bytes": 10_000, "placements": 100, "strangers_bytes": 10_000}
    totals, _ = Room(tmp_path)._load()
    assert totals and totals.strangers.sender_bytes == 300
    del record["strangers"]
    kept._write("room", record)
    assert kept._load()[0] == Totals(10_000, 100, 10_000, Limits())


def test_one_large_file_of_a_stranger_leaves_room_for_known_senders(tmp_path):
    kept = opened(tmp_path, strangers=4000)
    assert ask(kept, reserve(peer_id(10), size=4001)) == "full"
    assert ask(kept, reserve(peer_id(10), size=4000)) == "reserved"
    assert ask(kept, reserve(peer_id(11), size=1)) == "full"
    assert ask(kept, reserve(S, size=6000)) == "reserved"
    assert kept.taken(NOW) == (2, 10_000)


def test_an_address_is_kept_with_its_placement_but_not_over_a_restart(tmp_path):
    kept = opened(tmp_path, strangers=10_000)
    assert [ask(kept, reserve(peer_id(n))) for n in (10, 11)] == ["reserved"] * 2
    for n in range(room.ADDRESSES + 5):
        assert kept._requests.may_ask(f"other {n}", NOW + 1)
    hours = kept._requests.hours
    assert "192.0.2.1" not in hours and len(hours) == room.ADDRESSES
    assert ask(kept, reserve(peer_id(12)), now=NOW + 1) == "full"
    again = Room(tmp_path)
    again.trust = kept.trust
    assert ask(again, reserve(peer_id(12)), now=NOW + 1) == "reserved"


@pytest.mark.parametrize("op", ["status", "stop"])
@pytest.mark.parametrize("when", [NOW - 1, NOW + room.LASTS])
def test_an_ended_reservation_does_not_return_when_the_clock_recovers(tmp_path, op, when):
    kept = opened(tmp_path)
    assert ask(kept, reserve()) == "reserved"
    request = {"op": op, "hold_id": "a", "sender": S}
    assert ask(kept, request, now=when) == "unknown"
    assert ask(Room(tmp_path), request | {"op": "status"}) == "unknown"


def test_a_stranger_that_reserves_and_stops_in_turn_leaves_nothing(tmp_path):
    kept, one = opened(tmp_path, strangers=10_000), peer_id(10)

    def turn(n, now):
        stop = {"op": "stop", "hold_id": f"t-{n}", "sender": one}
        return ask(kept, reserve(one, f"t-{n}"), now=now), ask(kept, stop, now=now)

    for n in range(room.REQUESTS):
        assert turn(n, NOW) == ("reserved", "stopped")
        assert kept._load()[1] == []
        assert not kept._from
    assert turn(99, NOW + room.HOUR - 1) == ("full", "unknown")
    assert ask(kept, reserve(peer_id(11))) == "full"
    assert ask(kept, reserve(peer_id(12)), room.RELAYED) == "reserved"
    assert turn(99, NOW + room.HOUR) == ("reserved", "stopped")


def test_the_app_hears_of_one_question_for_a_stranger_and_eight_in_all(tmp_path):
    async def go():
        kept, open = opened(tmp_path, strangers=10_000), asyncio.Event()

        async def later(request):
            await open.wait()
            return Answer("full")

        def start(n):
            return asyncio.create_task(answer(kept, reserve(peer_id(n)), f"192.0.2.{n}", decide=later))

        waiting = [start(n) for n in range(10, 18)]
        await asyncio.sleep(0.01)
        assert await start(10) == "full" and await start(18) == "full"
        assert not any(task.done() for task in waiting) and len(kept._asking) == room.QUESTIONS
        open.set()
        assert await asyncio.gather(*waiting) == ["full"] * 8 and not kept._asking

    run(go())


def test_of_two_requests_at_once_the_last_room_goes_to_one(tmp_path):
    """The app sees room for either, and says yes to both."""

    async def go():
        kept, both, seen = opened(tmp_path), asyncio.Event(), []

        async def later(request):
            seen.append(request.all)
            if len(seen) == 2:
                both.set()
            await both.wait()
            return YES

        requests = (reserve(id=id, size=6000) for id in ("a", "b"))
        states = await asyncio.gather(*(answer(kept, request, decide=later) for request in requests))
        assert sorted(states) == ["full", "reserved"] and seen == [(0, 0), (0, 0)]
        assert kept.taken(NOW) == (1, 6000)

    run(go())


@pytest.mark.parametrize(
    ("sender", "act", "wanted"),
    [
        (S, lambda kept: kept.open(None), "denied"),
        (S, lambda kept: kept.trust.unpair(S), "denied"),
        (S, lambda kept: kept.open(Totals(99, 100)), "full"),
        (H2, lambda kept: kept.open(Totals(10_000, 100)), "denied"),
    ],
    ids=["holding off", "unpaired", "a smaller room", "strangers off"],
)
def test_a_yes_counts_for_nothing_once_the_person_turned_it_off(tmp_path, sender, act, wanted):
    kept = opened(tmp_path, strangers=10_000)

    async def slow(request):
        act(kept)
        return YES

    assert ask(kept, reserve(sender), decide=slow) == wanted
    assert kept.taken(NOW) == (0, 0)


def test_a_permission_that_ends_while_the_app_decides_is_denied(tmp_path):
    kept, times = opened(tmp_path), iter([NOW, NOW + 90 * DAY])

    async def go():
        request = reserve(expires_at_ms=NOW + 100 * DAY)
        return await kept.answer(request, H, S, room.RELAYED, yes, lambda: 2**60, lambda: next(times))

    reply, reserved = asyncio.run(go())
    assert reply and reply["state"] == "denied" and not reserved


def test_an_app_that_says_nothing_reserves_nothing(tmp_path, monkeypatch):
    monkeypatch.setattr(room, "ANSWER", 0.05)
    kept = opened(tmp_path)

    async def silent(request):
        await asyncio.sleep(60)

    assert ask(kept, reserve(), decide=silent) is None
    assert kept.taken(NOW) == (0, 0)


def test_what_the_person_ends_is_freed(tmp_path):
    kept = opened(tmp_path, strangers=10_000, known=(S, H2))
    for sender in (S, H2, peer_id(12)):
        assert ask(kept, reserve(sender)) == "reserved"
    kept.trust.unpair(S)
    assert [p["sender"] for p in kept._load()[1]] == [H2, peer_id(12)]
    assert ask(kept, reserve(S)) == "denied"
    kept.open(Totals(1, 1))  # a smaller room keeps what is there, but not strangers
    assert [p["sender"] for p in kept._load()[1]] == [H2]
    kept.open(None)
    assert kept.taken(NOW) == (0, 0) and ask(kept, reserve(H2)) == "denied"


def test_unpairing_one_sender_keeps_the_records_of_another(tmp_path):
    kept = opened(tmp_path, known=(S, H2))
    kept.open(Totals(10_000, 1))  # one record for each known sender
    for sender, ends in ((S, lambda: kept.free(S)), (H2, lambda: kept.trust.unpair(H2))):
        assert ask(kept, reserve(sender)) == "reserved"
        totals, [held] = kept._load()
        held |= {"file": "0" * 32, "offset": 100, "evidence": {}, "digest": "00"}
        kept.path(held).write_bytes(bytes(100))
        kept._store(totals, [held])
        ends()
    assert kept.taken(NOW) == (0, 0)
    assert ask(kept, {"op": "status", "hold_id": "a", "sender": S}) == "dropped"


def held(kept, sender, name, file):
    """A placement whose file came whole and was committed."""
    assert ask(kept, reserve(sender, name)) == "reserved"
    totals, placed = kept._load()
    p = next(x for x in placed if x["sender"] == sender and x["hold_id"] == name)
    p |= {"file": f"{file:032x}", "offset": 100, "evidence": {}, "digest": "00"}
    kept.path(p).write_bytes(bytes(100))
    kept._store(totals, placed)


def test_unpair_trims_records_that_become_strangers(tmp_path):
    kept = opened(tmp_path, known=(H2,), strangers=10_000)
    kept.open(Totals(10_000, 2, 10_000))
    stranger = peer_id(12)

    for n in range(2):
        held(kept, H2, f"b{n}", n)
        kept.free(H2)
    held(kept, stranger, "c", 2)
    kept.free(stranger)
    held(kept, H2, "live", 3)
    kept.trust.unpair(H2)
    assert len(kept._read("room")["ended"]) == 2


def test_holding_off_and_on_trims_ended_records(tmp_path):
    kept = opened(tmp_path, known=(S,), strangers=10_000)
    kept.open(Totals(10_000, 2, 10_000))

    held(kept, S, "old", 0)
    kept.free(S)
    held(kept, S, "live1", 1)
    held(kept, S, "live2", 2)
    kept.open(None)
    kept.open(Totals(10_000, 2, 10_000))
    assert len(kept._read("room")["ended"]) == 2


def test_a_record_that_cannot_be_read_does_not_stop_the_person(tmp_path):
    kept = opened(tmp_path)
    (kept.folder / "room.json").write_text("{")
    with pytest.raises(ValueError):
        kept.trust.unpair(S)
    assert kept.trust.revoked(S)
    kept.open(None)
    assert kept.taken() == (0, 0)


# --- The sender ---


def placed(home, holder=H):
    """A placement of S, which has a permission of R for any holder."""
    now = holding.now_ms()
    holding.Holding(home).answer({"op": "allow", "permission": permit(now=now)}, S, R, True)
    kept = Placements(home)
    return kept, kept.place(S, holder, R, 100, now + DAY)


def said(request, state, **times):
    return {k: request[k] for k in ("op", "hold_id", "sender")} | {"state": state} | times


def test_a_sender_takes_no_later_deadline_than_it_asked_for(tmp_path):
    kept, id = placed(tmp_path)
    request = kept.due(id)
    ends = request["expires_at_ms"]
    for bad in (
        said(request, "reserved", reserve_until_ms=1, expires_at_ms=ends + 1),
        said(request, "reserved", expires_at_ms=ends),
        said(request, "reserved", reserve_until_ms=1),
        said(request, "later"),
        said(request, "full") | {"hold_id": "other"},
        said(request, "full") | {"sender": R},
        None,
    ):
        assert not kept.heard(request, bad)
        assert kept.all()[id]["state"] == "reserving" and kept.due(id) == request
    assert kept.heard(request, said(request, "reserved", reserve_until_ms=1, expires_at_ms=ends))
    assert kept.all()[id]["state"] == "reserved"


def test_a_reservation_that_comes_after_a_stop_is_stopped_again(tmp_path):
    kept, id = placed(tmp_path)
    request = kept.due(id)
    kept.stop(id)
    stop = kept.due(id)
    assert stop["op"] == "stop" and kept.heard(stop, said(stop, "unknown"))
    assert kept.due(id) is None
    late = said(request, "reserved", reserve_until_ms=1, expires_at_ms=request["expires_at_ms"])
    assert kept.heard(request, late)
    assert kept.due(id) == stop


@pytest.mark.parametrize("when", [NOW + 90 * DAY, NOW - hold.MAX_AHEAD_MS - 1])
def test_a_retry_needs_a_permission_that_still_covers_the_placement(tmp_path, when):
    holding.Holding(tmp_path).answer({"op": "allow", "permission": permit()}, S, R, True, NOW)
    kept = Placements(tmp_path)
    id = kept.place(S, H, R, 100, NOW + 91 * DAY, NOW)
    assert id is not None
    request = kept.due(id, NOW)
    assert request and request["op"] == "reserve"
    assert kept.heard(request, said(request, "full"), NOW)
    assert kept.due(id, NOW + 90 * DAY - 1) == request
    stop = kept.due(id, when)
    assert stop and stop["op"] == "stop"
    assert Placements(tmp_path).all(NOW)[id]["state"] == "stopping"


def test_a_sender_asks_only_with_a_permission_and_stops_without_it(tmp_path):
    kept, id = placed(tmp_path)
    assert kept.place(S, H, H2, 100, holding.now_ms() + DAY) is None  # H2 gave none
    assert kept.place(S, H, R, 10_001, holding.now_ms() + DAY) is None
    with pytest.raises(hold.Invalid):
        kept.place(S, H, R, 100, 1)
    holding.Holding(tmp_path).end_trust(R)
    assert kept.due(id)["op"] == "stop"
    assert kept.all(holding.now_ms() + 2 * DAY)[id]["state"] == "expired"


# --- A session ---


def test_two_peers_ask_and_stop_also_after_a_restart(tmp_path):
    async def go():
        async with device(tmp_path / "s") as s, device(tmp_path / "h") as h:
            sender, holder = s[0], h[0]
            now = holding.now_ms()
            permission = hold.Permission("p", R, sender.id, holder.id, 10_000, now, now + 90 * DAY)
            allow = {"op": "allow", "permission": hold.sign_permission(SEED, permission)}
            sender.holds.answer(allow, sender.id, R, True)

            def place():
                return sender.placements.place(sender.id, holder.id, R, 6000, now + DAY)

            ours, _ = await meet(s, h)
            closed, first, second = place(), place(), place()
            assert await ours.settle_hold(closed) == "denied"
            pair(holder, sender)
            holder.room.open(Totals(10_000, 10))
            # An app that decides nothing, and then one that does not know its disk.
            assert await ours.settle_hold(place()) == "denied"
            holder.hold = yes
            assert await ours.settle_hold(first) == "full"
            holder.hold_free = lambda: 2**40
            assert [await ours.settle_hold(id) for id in (first, first, second)] == ["reserved", "reserved", "full"]
            until = sender.placements.all()[first]["reserve_until_ms"]
            # Nothing of it is in memory.
            holder.room, sender.placements = Room(tmp_path / "h"), Placements(tmp_path / "s")
            holder.room.trust = holder.trust
            assert await ours.settle_hold(first) == "reserved"
            assert sender.placements.all()[first]["reserve_until_ms"] == until
            sender.placements.stop(first)
            assert await ours.settle_hold(first) == "gone" and holder.room.taken() == (0, 0)
            assert await ours.settle_hold(second) == "reserved"
            await ours.end()

    run(go())


def test_a_session_that_is_ending_does_not_ask_the_app(tmp_path):
    async def go():
        async with device(tmp_path / "s") as s, device(tmp_path / "h") as h:
            sender, holder = s[0], h[0]
            pair(holder, sender)
            holder.room.open(Totals(10_000, 10))
            asked, now = [], holding.now_ms()

            async def app(request):
                asked.append(request)
                return YES

            holder.hold, holder.hold_free = app, lambda: 2**40
            permission = hold.Permission("p", R, sender.id, holder.id, 10_000, now, now + 90 * DAY)
            allow = {"op": "allow", "permission": hold.sign_permission(SEED, permission)}
            sender.holds.answer(allow, sender.id, R, True)
            id = sender.placements.place(sender.id, holder.id, R, 100, now + DAY)
            ours, theirs = await meet(s, h)
            said = []

            class Stream:
                async def say(self, message):
                    said.append(message)

            request = sender.placements.due(id)
            theirs._ending.set()
            assert not await theirs._answer_hold(Stream(), request)
            assert not asked and not said and holder.room.taken() == (0, 0)
            await ours.end()

    run(go())


def test_the_address_is_that_of_the_path_in_use():
    class Conn:
        def __init__(self, *paths):
            self.all = paths

        def paths(self):
            return self.all

    def path(address, used=True, is_ip=True):
        return type("Path", (), {"remote_addr": address, "is_selected": used, "is_ip": is_ip})

    assert room.address_of(Conn(path("192.0.2.7:1", False), path("192.0.2.8:1"))) == "192.0.2.8"
    assert room.address_of(Conn(path("[2001:db8::1:2]:5"))) == "2001:db8::/64"
    assert room.address_of(Conn(path("[::ffff:192.0.2.8]:5"))) == "192.0.2.8"
    relayed = [(), (path("https://relay.example", is_ip=False),), (path("192.0.2.8:1", False),)]
    assert {room.address_of(Conn(*paths)) for paths in relayed} == {room.RELAYED}


@pytest.mark.parametrize("after", [False, True])
def test_a_holder_may_die_at_either_write(tmp_path, monkeypatch, after):
    stop = {"op": "stop", "hold_id": "a", "sender": S}
    write = Room._write
    kept = opened(tmp_path)

    def dies(self, name, record):
        if after:
            write(self, name, record)
        raise KeyboardInterrupt

    for request, wanted in ((reserve(), "reserved"), (stop, "unknown" if after else "stopped")):
        with monkeypatch.context() as patch, pytest.raises(KeyboardInterrupt):
            patch.setattr(Room, "_write", dies)
            ask(kept, request)
        kept = Room(tmp_path)
        kept.trust = Trust(tmp_path)
        assert ask(kept, request) == wanted
        assert kept.taken(NOW)[0] == (request is not stop)
