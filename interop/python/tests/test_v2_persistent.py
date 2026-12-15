"""Several transfers over one connection, from both sides (§4.2)."""

import asyncio
from contextlib import asynccontextmanager

from peerdrop_py import rules
from peerdrop_py.v2 import persistent
from peerdrop_py.v2.pause import Stop, Stops
from test_peer import Pair, run, statuses
from test_v2_code import without_a_token


@asynccontextmanager
async def both_ways(home):
    """One connection, and what each of its two sides starts transfers with."""
    async with Pair(home) as pair:
        theirs = asyncio.get_running_loop().create_future()

        async def connected(session, first):
            theirs.set_result(session)
            await session.run(first)

        pair.a.connected = connected
        for peer, inbox in (pair.a, "at-a"), (pair.b, "at-b"):
            peer.inbox, peer.ask = home / inbox, lambda offer: asyncio.sleep(0, True)
        addrs = without_a_token(pair.a).addrs
        ours = await persistent.connect(pair.b, rules.Link(pair.a.id, "push", [], addrs, None))
        try:
            yield pair, ours, await theirs
        finally:
            await ours.end()
        assert ours.conn.close_reason() is not None


def names(folder):
    return sorted(p.name for p in folder.iterdir() if p.name != rules.PARTIALS)


def files(home, *made):
    for name in made:
        (home / name).write_bytes(name.encode() * 100_000)
    return [home / name for name in made]


def test_transfers_at_once_after_another_and_from_both_sides(tmp_path):
    async def go():
        async with both_ways(tmp_path) as (pair, ours, theirs):
            one, two, back, later = files(tmp_path, "one", "two", "back", "later")
            asked = asyncio.Semaphore(0)

            async def together(offer):
                """Nobody has an answer before both were asked."""
                asked.release()
                while asked._value < 2:
                    await asyncio.sleep(0.01)
                return True

            pair.a.ask = together
            outs = await asyncio.gather(
                ours.push([one]), ours.push([two]), theirs.push([back])
            )
            assert [statuses(out) for out in outs] == [{"saved"}] * 3
            assert statuses(await ours.push([later])) == {"saved"}
            for out in outs[:2]:  # each has a receipt of its own, for the side that sent it
                found = await ours.check(out["delivery_id"])
                assert [i["status"] for i in found["items"].values()] == ["saved"]
                assert (await theirs.check(out["delivery_id"]))["state"] == "unknown"
            assert names(tmp_path / "at-a") == ["later", "one", "two"]
            assert names(tmp_path / "at-b") == ["back"]
            assert len(pair.a.serving) == 1

    run(go())


def test_each_transfer_has_its_own_proof_whichever_side_starts_it(tmp_path):
    async def go():
        async with both_ways(tmp_path) as (pair, ours, theirs):
            up, down = files(tmp_path, "up", "down")
            pair.a.inbox = pair.b.inbox = None  # nothing without a token
            at_a = pair.a.issue("push", tmp_path / "in-a").token
            at_b = pair.b.issue("push", tmp_path / "in-b").token
            share_a = pair.a.issue("pull", down).token
            share_b = pair.b.issue("pull", up).token
            outs = await asyncio.gather(
                ours.push([up], token=at_a),
                theirs.push([down], token=at_b),
                ours.fetch(tmp_path / "got-a", token=share_a),
                theirs.fetch(tmp_path / "got-b", token=share_b),
            )
            assert [statuses(out) for out in outs] == [{"saved"}] * 4, outs
            assert (await ours.push([up], token=at_b))["declined"] == "token_invalid"
            assert (await ours.push([up]))["declined"] == "unauthorized"

    run(go())


def test_stopping_one_leaves_the_others_alone(tmp_path):
    async def go():
        async with both_ways(tmp_path) as (pair, ours, _):
            answers = asyncio.Event()
            pair.a.ask = lambda offer: answers.wait()
            wishes = Stops()
            (good,) = files(tmp_path, "good")
            stopped = asyncio.create_task(ours.push(text="no", wishes=wishes))
            other = asyncio.create_task(ours.push([good]))
            await asyncio.sleep(0.2)
            wishes.add(Stop("cancel"))
            out = await stopped
            assert (statuses(out), out["cancelled"]) == ({"cancelled"}, True)
            answers.set()
            assert statuses(await other) == {"saved"}
            assert names(tmp_path / "at-a") == ["good"]

    run(go())


def test_a_stop_said_again_is_kept_once():
    """The other peer may say the same for ever (§6.7)."""
    stops = Stops()
    for _ in range(1000):
        stops.add(Stop("pause", frozenset({"a", "b"})))
        stops.add(Stop("pause", frozenset({"a"})))
        stops.add(Stop("pause"))
    stops.add(Stop("cancel", frozenset({"b"})))
    stops.add(Stop("cancel", frozenset({"b"})))
    assert len(stops.all) == 3
    assert [stops.halt_of(i) for i in "abc"] == ["pause", "cancel", "pause"]
    assert stops.halt() == "pause" and stops.halt_by_name("a") == "pause"
    stops.add(Stop("cancel"))
    assert [stops.halt_of(i) for i in "abc"] == ["cancel"] * 3
    for _ in range(100):
        stops.add(Stop("pause", frozenset({"c"})))
    assert len(stops.all) == 4


def test_a_link_does_not_show_its_token():
    link = rules.Link("p" * 64, "push", [], [], "pdt_secret")
    assert "pdt_secret" not in repr(link)
