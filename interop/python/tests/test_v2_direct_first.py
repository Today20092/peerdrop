"""Direct first (§11.11): the sender tries the recipient itself while a holder has its copy on standby."""

import asyncio
import os
import time
from types import SimpleNamespace

import pytest
from test_v2_holding import meet
from test_v2_pickup import B, run, trio

from peerdrop_py.rules import Lost, item_digest
from peerdrop_py.v2 import holding, persistent, pull, room, upload
from peerdrop_py.v2.pause import Stop, Stops

pytestmark = pytest.mark.usefixtures("loopback_only")


class Clock:
    """The elapsed time that a holder counts, which these tests move on."""

    def __init__(self, monkeypatch):
        self.at = time.monotonic() // 1  # `upload` reads the real one; whole, so that adding 60 is exact
        monkeypatch.setattr(room, "time", SimpleNamespace(monotonic=lambda: self.at))


def lets_in(t, answer=True):
    """The recipient's app answers the direct offers of the sender. Returns what it was asked."""
    asked, r = [], t.r[0]

    async def ask(offer):
        asked.append(offer)
        return answer

    r.ask = ask
    r.trust.pin(t.s_id, [], "the sender")
    return asked


async def direct(t, s, path):
    ours, _ = await meet(s, t.r)
    try:
        return await ours.push([path], delivery="album")
    finally:
        await ours.end()


def state(t, id):
    [p] = [p for p in t.h[0].room._load()[1] if p["hold_id"] == id]
    return "standby" if "standby" in p else "held" if "evidence" in p else "partial"


def test_standby_lasts_as_long_as_it_is_renewed(tmp_path, monkeypatch):
    clock = Clock(monkeypatch)

    async def go():
        async with trio(tmp_path) as t, t.sender() as s:
            path = t.source()
            id, snapshot = t.place(s, path)
            ours, _ = await meet(s, t.h)
            with path.open("rb") as source:
                assert await ours.upload_hold(id, snapshot, source, standby=True) == "standby"
            assert "secret" not in t.s.placements._load(1)[id]
            stored = t.h[0].room.folder / "room.json"
            before = stored.read_bytes()
            for _ in range(5):
                clock.at += 59
                assert await t.deliver(id) == "later"
                assert await ours.commit_hold(id, standby=True) == "standby"
            for _ in range(70):  # more than the operations without a result that a session may have
                assert await ours.commit_hold(id, standby=True) == "standby"
            assert stored.read_bytes() == before and not t.asked
            assert await ours.settle_hold(id) == "standby"
            clock.at += 60
            assert await ours.settle_hold(id) == "held"
            assert state(t, id) == "held"
            # There is no way back, neither at the holder nor for the sender.
            commit = {k: v for k, v in t.s.placements._load(1)[id]["evidence"].items()}
            ask = {"type": room.TYPE, "op": "commit", "hold_id": id, "sender": t.s_id, "standby": True} | commit
            held = t.s.placements.all()[id]
            ask |= {"upload_id": held["request"]["upload_id"], "sealed_blake3": held["digest"]}
            reply, _ = t.h[0].room._look(ask, t.h[0].id, t.s_id, room.now_ms()), None
            assert reply and reply["state"] == "held" and state(t, id) == "held"
            assert not t.s.placements.heard(ask, reply | {"state": "standby"})
            assert t.s.placements.commit(id, standby=True) is None
            assert await t.deliver(id) == "saved"
            await ours.end()

    run(go())


def test_only_a_renewal_is_free(tmp_path):
    """Any other answer to a `commit` counts as an operation that came to nothing."""

    async def go():
        async with trio(tmp_path) as t, t.sender() as s:
            path = t.source()
            id, snapshot = t.place(s, path)
            ours, _ = await meet(s, t.h)
            with path.open("rb") as source:
                assert await ours.upload_hold(id, snapshot, source, standby=True) == "standby"
            commit = t.s.placements.commit(id, standby=True)
            assert commit
            denied = 0
            with pytest.raises(Lost):
                while denied <= 64:
                    said = await ours._ask_hold(commit | {"envelope": "another"})
                    if not said:
                        raise Lost
                    assert said["state"] == "denied"
                    denied += 1
            assert 0 < denied <= 64 and state(t, id) == "standby"

    run(go())


def test_a_restarted_holder_waits_once_more(tmp_path, monkeypatch):
    clock = Clock(monkeypatch)

    async def go():
        async with trio(tmp_path) as t:
            id = await t.hand_off(t.source(), standby=True)
            clock.at += 59
            t.h[0].room._renewed.clear()  # which only this process knew
            assert await t.deliver(id) == "later"
            clock.at += 59
            assert await t.deliver(id) == "later"
            clock.at += 1
            assert await t.deliver(id) == "saved"
            assert await t.sender_hears(id) == "saved"

    run(go())


@pytest.mark.parametrize("known", [True, False])
def test_a_failed_direct_attempt_leaves_it_to_the_holder(tmp_path, monkeypatch, known):
    """Also with a holder that does not say that it knows standby: it hears of none."""
    said, real = [], room.Room._look
    if not known:
        reply = room._reply

        def older(*args):
            return {k: v for k, v in reply(*args).items() if k != "standby"}

        monkeypatch.setattr(room, "_reply", older)

    def look(self, request, *args):
        said.append((request["op"], request.get("standby")))
        return real(self, request, *args)

    monkeypatch.setattr(room.Room, "_look", look)

    async def go():
        async with trio(tmp_path) as t, t.sender() as s:
            path = t.source()
            id, snapshot = t.place(s, path)
            ours, _ = await meet(s, t.h)
            with path.open("rb") as source:
                now = await ours.upload_hold(id, snapshot, source, standby=True)
                assert now == ("standby" if known else "reserved")
            assert [ask for ask in said if ask[0] == "commit"] == [("commit", True)] * known
            # Nobody lets the direct offer in. Now the holder may present the file.
            assert "declined" in str(await direct(t, s, path))
            if known:
                assert await ours.commit_hold(id) == "held"
            else:  # it has every byte, so nobody reads the source again
                assert await ours.upload_hold(id, snapshot, None) == "held"
            assert said[-1] == ("commit", False)
            assert await ours.commit_hold(id) == "held"
            await ours.end()
            assert await t.deliver(id) == "saved" and len(t.saved()) == 1

    run(go())


def test_a_lost_commit_does_not_end_the_standby(tmp_path, monkeypatch):
    async def go():
        async with trio(tmp_path) as t, t.sender() as s:
            path = t.source()
            id, snapshot = t.place(s, path)
            ours, _ = await meet(s, t.h)
            ask = persistent.Session._ask_hold

            async def lossy(self, request):
                return None if request["op"] == "commit" else await ask(self, request)

            with path.open("rb") as source:
                with monkeypatch.context() as patch:
                    patch.setattr(persistent.Session, "_ask_hold", lossy)
                    assert await ours.upload_hold(id, snapshot, source, standby=True) is None
                assert state(t, id) == "partial"
                assert await ours.upload_hold(id, snapshot, source, standby=True) == "standby"
                assert await ours.upload_hold(id, snapshot, source) == "held"
            await ours.end()

    run(go())


def halfway(monkeypatch, length) -> Stops:
    """What pauses the next upload once so many of its bytes were read."""
    wishes, read, left = Stops(), upload.SealedReader.read, length
    loop = asyncio.get_running_loop()

    def some(self, n):
        nonlocal left
        data = read(self, n)
        if left > 0 >= left - len(data):
            loop.call_soon_threadsafe(wishes.add, Stop("pause", None, "user_paused"))
        left -= len(data)
        return data

    monkeypatch.setattr(upload.SealedReader, "read", some)
    return wishes


@pytest.mark.parametrize("arrives", [True, False])
def test_the_recipient_accepts_directly_in_the_middle_of_the_upload(tmp_path, monkeypatch, arrives):
    async def go():
        async with trio(tmp_path) as t, t.sender() as s:
            data = os.urandom(6 * B)
            path = t.source(data)
            id, snapshot = t.place(s, path)
            t.h[0].room.set_rate(None, 8 * B)
            ours, _ = await meet(s, t.h)
            with path.open("rb") as source:
                with monkeypatch.context() as patch:
                    wishes = halfway(patch, 3 * B)
                    assert await ours.upload_hold(id, snapshot, source, standby=True, wishes=wishes) is None
                [p] = t.h[0].room._load()[1]
                kept = p["offset"]
                assert state(t, id) == "partial" and 0 < kept < p["sealed_bytes"]
                # A commit now would be the end of this upload, so none is sent.
                assert await ours.commit_hold(id) == "reserved"
                assert "commit_sent" not in t.s.placements._load(1)[id]
                if arrives:
                    lets_in(t)
                    assert [i["status"] for i in (await direct(t, s, path))["items"]] == ["saved"]
                    t.s.placements.stop(id)
                    assert await ours.settle_hold(id) == "gone"
                    assert not t.sealed_files() and t.h[0].room.taken() == (0, 0)
                else:
                    assert await ours.upload_hold(id, snapshot, source) == "held"
                    [p] = t.h[0].room._load()[1]
                    assert p["received"] <= p["sealed_bytes"] + B, "it began again"
                    assert await t.deliver(id) == "saved"
            await ours.end()
            assert t.saved() == [data] and len(t.asked) == (not arrives)

    run(go())


def test_a_stop_that_gets_lost_after_a_direct_save(tmp_path, monkeypatch):
    clock = Clock(monkeypatch)

    async def go():
        async with trio(tmp_path) as t:
            path = t.source(b"direct")
            id = await t.hand_off(path, standby=True)
            asked = lets_in(t)
            async with t.sender() as s:
                assert [i["status"] for i in (await direct(t, s, path))["items"]] == ["saved"]
                s[0].placements.stop(id)  # and it is gone before it can say so
            clock.at += 60
            assert await t.deliver(id) == "saved"
            assert len(asked) == 1 and not t.asked and t.saved() == [b"direct"] and not t.sealed_files()
            assert await t.sender_hears(id) == "saved"

    run(go())


def test_a_no_to_the_direct_offer_is_no_second_question(tmp_path, monkeypatch):
    clock = Clock(monkeypatch)

    async def go():
        async with trio(tmp_path) as t, t.sender() as s:
            path = t.source()
            id, snapshot = t.place(s, path)
            ours, _ = await meet(s, t.h)
            with path.open("rb") as source:
                assert await ours.upload_hold(id, snapshot, source, standby=True) == "standby"
            asked = lets_in(t, answer=False)
            assert "user_declined" in str(await direct(t, s, path))
            t.s.placements.stop(id)
            assert await ours.settle_hold(id) == "gone"
            await ours.end()
            clock.at += 60
            with pytest.raises(ValueError):
                await t.deliver(id)
            assert len(asked) == 1 and not t.asked and not t.saved() and not t.sealed_files()

    run(go())


@pytest.mark.parametrize("later", [False, True])
def test_a_no_to_the_direct_offer_counts_at_a_holder_that_never_heard_the_stop(tmp_path, later):
    """`later`: the person took it after all when the sender asked again, and that attempt broke off."""

    async def go():
        async with trio(tmp_path) as t:
            path = t.source()
            id, r = await t.hand_off(path), t.r[0]
            async with t.sender() as s:
                asked = lets_in(t, answer=False)
                assert "user_declined" in str(await direct(t, s, path))
                if later:
                    lets_in(t)
                    receive = r._move
                    r._move = refuse_the_name
                    await direct(t, s, path)
                    r._move = receive
            assert await t.deliver(id) == ("saved" if later else "declined")
            assert len(asked) == 1 and len(t.asked) == later and len(t.saved()) == later

    def refuse_the_name(*_):
        raise OSError("no room")

    run(go())


def test_fetching_neither_records_nor_clears_a_refusal(tmp_path):
    async def go():
        async with trio(tmp_path) as t, t.sender() as s:
            path, recipient = t.source(), t.r[0]
            t.place(s, path)
            link, into = s[0].issue("pull", path), tmp_path / "fetch"
            offered = []

            async def refuse(offer):
                offered.append(item_digest(offer["items"][0]))
                return False

            first = await pull.fetch(recipient, link, into, choose=refuse)
            assert first["declined"] == "user_declined"
            file = t.s_id, first["delivery_id"], offered[0]
            assert not recipient.holds.has_refused(*file, holding.now_ms())
            recipient.holds.note_answer(*file, False)
            recipient.max_bytes = 1
            again = await pull.fetch(recipient, link, into)
            assert again["declined"] == "too_large" and again["delivery_id"] == first["delivery_id"]
            assert recipient.holds.has_refused(*file, holding.now_ms())
            recipient.max_bytes = None
            fetched = await pull.fetch(recipient, link, into)
            assert fetched["items"][0]["status"] == "saved"
            known, _ = recipient._remembered(t.s_id, first["delivery_id"])
            record = {"delivery": first["delivery_id"], "item": "1", "blake3": known["items"]["1"][1]}
            assert not await recipient.pickups._saved(t.s_id, record)

    run(go())


def test_a_directory_takes_no_place_among_refused_files(tmp_path):
    async def go():
        async with trio(tmp_path) as t, t.sender() as s:
            t.place(s, t.source())
            lets_in(t, answer=False)
            folder = tmp_path / "empty"
            folder.mkdir()
            assert "user_declined" in str(await direct(t, s, folder))
            assert not t.r[0].holds._read(f"refused-{t.s_id}")

    run(go())


def test_both_ways_at_once_save_one_file(tmp_path, monkeypatch):
    """The holder presents it too early, while the direct attempt still runs."""

    async def go():
        async with trio(tmp_path) as t:
            path = t.source(b"both")
            id = await t.hand_off(path)
            lets_in(t)
            r, asking, answer = t.r[0], asyncio.Event(), asyncio.Event()

            async def ask(offer):
                asking.set()
                await answer.wait()
                return True

            r.ask = ask
            async with t.sender() as s:
                sending = asyncio.create_task(direct(t, s, path))
                await asking.wait()
                early = asyncio.create_task(t.deliver(id))
                await asyncio.wait({early}, timeout=2)
                answer.set()
                assert [i["status"] for i in (await sending)["items"]] == ["saved"]
                assert await early in ("later", "saved")
            assert await t.deliver(id) == "saved"
            assert t.saved() == [b"both"] and not t.sealed_files()
            return len(t.asked)

    assert run(go()) == 0
