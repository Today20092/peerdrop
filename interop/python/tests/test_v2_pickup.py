"""A recipient takes a held file from a holder (§11.11), between three peers that only this device can
reach. The sender is switched off after the hand-off."""

import asyncio
import errno
import os
import subprocess
import sys
import time
from contextlib import asynccontextmanager
from io import BytesIO
from pathlib import Path

import pytest
from test_peer import refuse_a_sync
from test_v2_hold_room import yes
from test_v2_holding import DAY, GIB, OTHER, SEED, H, R, S, device, meet, pair

from peerdrop_py import rules
from peerdrop_py.peer import Peer
from peerdrop_py.rules import Lost
from peerdrop_py.v2 import hold, holding, persistent, pickup, room, seal
from peerdrop_py.v2.holding import Choice, Holding
from peerdrop_py.v2.room import Placements, Totals
from peerdrop_py.v2.trust import KeyChanged, Trust

B, STRIDE = seal.B, seal.B + seal.TAG


def run(coroutine):
    return asyncio.run(asyncio.wait_for(coroutine, 45))


class Trio:
    """A holder and a recipient that run, and the home of a sender that mostly does not."""

    def __init__(self, home, h, r):
        self.home, self.h, self.r = home, h, r
        self.asked, self.says, self.events = [], "yes", []
        self.set_up(r[0])
        h[0].hold, h[0].hold_free = yes, lambda: 4 << 30
        h[0].room.open(Totals(3 << 30, 10))

    def set_up(self, recipient):
        recipient.inbox, recipient.held = self.home / "inbox", self.held
        recipient.report = self.events.append

    async def held(self, question):
        self.asked.append(question)
        return self.says

    def source(self, data=b"held", name="résumé.txt"):
        path = self.home / name
        path.write_bytes(data)
        return path

    @asynccontextmanager
    async def sender(self):
        async with device(self.home / "s") as s:
            yield s

    def place(self, s, path, h=None, any=False, delivery="album"):
        """The id of a file that the sender `s` wants the holder `h` to keep, and its snapshot."""
        holder, recipient = (h or self.h)[0], self.r[0]
        sender = self.s = s[0]
        self.s_id = sender.id
        if not holder.trust.paired(sender.id):
            pair(holder, sender)
        pair(sender, recipient)
        before = recipient.holds._given(holding.now_ms())[0].get(sender.id, Choice())
        holders = before.holders if any else tuple({*before.holders, holder.id})
        recipient.holds.choose(recipient.id, sender.id, Choice(holders, any, GIB))
        for request in recipient.holds.due(recipient.store.secret_key(), recipient.id, sender.id, True):
            sender.holds.answer(request, sender.id, recipient.id, True)
        item = seal.Item(delivery, "1", path.name, path.stat().st_mtime_ns // 1_000_000)
        snapshot = seal.Snapshot("v1", item)
        with path.open("rb") as source:
            ends = holding.now_ms() + DAY
            id = sender.placements.place_file(sender.id, holder.id, recipient.id, snapshot, source, ends)
        return id, snapshot

    async def hand_off(self, path, h=None, any=False, delivery="album", standby=False) -> str:
        """The sender leaves the file with the holder `h`, and is gone when this returns."""
        async with self.sender() as s:
            id, snapshot = self.place(s, path, h, any, delivery)
            ours, _ = await meet(s, h or self.h)
            with path.open("rb") as source:
                said = await ours.upload_hold(id, snapshot, source, standby=standby)
            assert said == ("standby" if standby else "held")
            await ours.end()
        return id

    async def deliver(self, id, h=None):
        """One attempt of the holder, on a new session."""
        ours, _ = await meet(h or self.h, self.r)
        try:
            return await ours.deliver_hold(self.s_id, id)
        finally:
            await ours.end()

    async def sender_hears(self, id, of="holder"):
        async with self.sender() as s:
            ours, _ = await meet(s, self.h if of == "holder" else self.r)
            said = await (ours.settle_hold(id) if of == "holder" else ours.hold_result(id))
            await ours.end()
            return said

    def saved(self) -> list:
        return sorted(f.read_bytes() for f in (self.home / "inbox").rglob("*") if f.is_file())

    def result(self, id):
        return self.r[0].holds.result(self.s_id, id)

    def sealed_files(self, h=None):
        return list((h or self.h)[0].room.folder.glob("*.sealed"))


@asynccontextmanager
async def trio(home, known=True):
    async with device(home / "h") as h, device(home / "r") as r:
        if known:
            pair(r[0], h[0])
        yield Trio(home, h, r)


def cut_at(monkeypatch, length):
    """The connection of the next pick-up breaks after so many of its sealed bytes."""
    opener = pickup.Taking._opener

    def cutting(self, save):
        write, left = opener(self, save), length

        def some(data):
            nonlocal left
            write(data[:left])
            left -= len(data[:left])
            if not left:
                self.serving.conn.close(0, b"")
                raise Lost

        return some

    monkeypatch.setattr(pickup.Taking, "_opener", cutting)


def opened_segments(monkeypatch) -> list:
    """The numbers of the segments that the recipient opens from now on."""
    seen, open_segment = [], seal.open_segment

    def spy(secret, verified, i, raw):
        seen.append(i)
        return open_segment(secret, verified, i, raw)

    monkeypatch.setattr(seal, "open_segment", spy)
    return seen


def stands_still(monkeypatch, save=False) -> asyncio.Event:
    """The next pick-up hangs after `accept`, or right after the save. Set once it does."""
    hangs, take = asyncio.Event(), pickup.Taking._take

    async def hanging(self, *args):
        if save:
            await take(self, *args)
        hangs.set()
        await asyncio.Event().wait()

    monkeypatch.setattr(pickup.Taking, "_take", hanging)
    return hangs


def hangs_after(monkeypatch, length) -> asyncio.Event:
    """The next pick-up gets so many of its sealed bytes, and then no more. Set once it has them."""
    hangs, body = asyncio.Event(), pickup.rules.read_file_body

    async def hanging(read, *args):
        left = length

        async def some(most):
            nonlocal left
            if not left:
                hangs.set()
                await asyncio.Event().wait()
            data = await read(min(most, left))
            left -= len(data)
            return data

        await body(some, *args)

    monkeypatch.setattr(pickup.rules, "read_file_body", hanging)
    return hangs


# --- The way of one file ---


@pytest.mark.parametrize("size", [0, 1, B, 2 * B + 73])
@pytest.mark.parametrize("any", [False, True])
def test_a_file_goes_over_a_holder_while_its_sender_is_off(tmp_path, size, any):
    """The five rules, from the choice of each person to one saved file and its signed result. With
    `any` the recipient never heard of the holder."""

    async def go():
        async with trio(tmp_path, known=False) as t:
            data = os.urandom(size)
            path = t.source(data)
            id = await t.hand_off(path, any=any)
            assert len(t.sealed_files()) == 1 and not t.asked
            assert await t.deliver(id) == "saved"
            [question] = t.asked
            assert question[:4] == (t.s_id, t.h[0].id, path.name, size) and not question.accepted_before
            assert question.modified_ms == path.stat().st_mtime_ns // 1_000_000
            assert t.saved() == [data] and (tmp_path / "inbox" / path.name).is_file()
            assert not t.sealed_files() and t.h[0].room.taken() == (0, 0)
            # Again, now also after a restart of the holder's records: no more bytes, and no question.
            assert await t.deliver(id) == "saved" and len(t.asked) == 1
            assert await t.sender_hears(id, "recipient") == "saved"
            assert await t.sender_hears(id) == "saved"
            assert not any or t.r[0].holds._given(0)[1][0]["holder"] == "any"
            assert "secret" not in str(t.r[0].holds._read(Holding._name(t.s_id, id)))

    run(go())


@pytest.mark.parametrize("taken_back", [False, True])
def test_a_holder_that_nobody_let_in_hears_nothing(tmp_path, taken_back):
    async def go():
        async with trio(tmp_path, known=False) as t:
            id, r = await t.hand_off(t.source(), any=True), t.r[0]
            if taken_back:  # the door shuts with the last one
                r.holds.choose(r.id, t.s_id, Choice((OTHER,), False, GIB))
            else:
                r.route_policy = "direct_only"
            assert await t.deliver(id) is None
            assert not t.asked and not t.result(id) and len(t.sealed_files()) == 1
            assert await t.sender_hears(id, "recipient") == "held"  # its `unknown` says nothing

    run(go())


def test_a_permission_that_was_taken_back_before(tmp_path):
    async def go():
        async with trio(tmp_path) as t:
            id, r = await t.hand_off(t.source()), t.r[0]
            r.holds.choose(r.id, t.s_id, None)
            assert await t.deliver(id) == "withdrawn"
            assert not t.asked and not t.saved() and not t.sealed_files()
            assert await t.sender_hears(id) == "withdrawn"

    run(go())


@pytest.mark.parametrize("act", ["permission", "sender", "holder"])
def test_what_the_person_ends_ends_a_pickup_that_runs(tmp_path, monkeypatch, act):
    async def go():
        async with trio(tmp_path) as t:
            id, r = await t.hand_off(t.source(b"x" * (B + 1))), t.r[0]
            hangs = stands_still(monkeypatch)
            work = asyncio.create_task(t.deliver(id))
            await hangs.wait()
            if act == "permission":
                r.holds.choose(r.id, t.s_id, None)
            else:
                r.trust.pin(t.s_id, [], "the sender")
                r.trust.unpair(t.s_id if act == "sender" else t.h[0].id)
            assert await work == ("withdrawn" if act == "permission" else None)
            assert not t.saved()
            assert len(t.sealed_files()) == (act != "permission")

    run(go())


@pytest.mark.parametrize("who", ["recipient", "sender"])
def test_an_end_in_the_middle_leaves_no_byte_of_it(tmp_path, monkeypatch, who):
    async def go():
        async with trio(tmp_path) as t:
            id, r = await t.hand_off(t.source(os.urandom(2 * B + 1))), t.r[0]
            hangs = hangs_after(monkeypatch, STRIDE + 100)
            work = asyncio.create_task(t.deliver(id))
            await hangs.wait()
            [partial] = (tmp_path / "inbox").rglob("*.part")
            assert partial.stat().st_size == B
            if who == "recipient":
                r.holds.choose(r.id, t.s_id, None)
                assert await work == "withdrawn"
            else:
                stop = {"op": "stop", "hold_id": id, "sender": t.s_id}
                assert t.h[0].room._look(stop, t.h[0].id, t.s_id, holding.now_ms())["state"] == "pending"
                assert await work == "later" and not t.result(id)
            assert not t.saved() and not t.sealed_files()
            assert not r.store.read("segments", [t.s_id, "album", "1"])

    run(go())


def test_the_permission_ends_after_the_last_byte(tmp_path, monkeypatch):
    async def go():
        async with trio(tmp_path) as t:
            id, r = await t.hand_off(t.source()), t.r[0]
            body = pickup.rules.read_file_body

            async def ends(*args):
                await body(*args)
                r.holds.choose(r.id, t.s_id, None)

            monkeypatch.setattr(pickup.rules, "read_file_body", lambda *a: ends(*a) if "blake3" in a[2] else body(*a))
            assert await t.deliver(id) == "withdrawn"
            assert not t.saved()

    run(go())


# --- Results that get lost ---


def test_a_lost_reply_after_the_save_stays_saved(tmp_path, monkeypatch):
    async def go():
        async with trio(tmp_path) as t:
            id, r, say = await t.hand_off(t.source()), t.r[0], persistent.Control.say

            async def lossy(self, message):
                if message.get("state") != "ended":
                    await say(self, message)

            with monkeypatch.context() as patch:
                patch.setattr(persistent.Control, "say", lossy)
                assert await t.deliver(id) is None
            assert t.saved() == [b"held"] and len(t.sealed_files()) == 1
            r.holds.choose(r.id, t.s_id, None)
            assert await t.deliver(id) == "saved"
            assert len(t.asked) == 1 and t.saved() == [b"held"]

    run(go())


@pytest.mark.parametrize("lost", ["result", "record"])
def test_a_recipient_that_restarts_before_the_result_signs_saved(tmp_path, monkeypatch, lost):
    """With `record` it died right after the file got its name: only the intention tells (§9.3)."""

    async def go():
        async with trio(tmp_path) as t:
            id, r = await t.hand_off(t.source()), t.r[0]
            real, intents = Holding.settle, []

            def full(*args, **kwargs):
                raise OSError("no room for the result")

            store = type(r.store)
            append = store.append

            def note(self, kind, key, value):
                if kind == "intents":
                    intents.append((key, value))
                append(self, kind, key, value)

            with monkeypatch.context() as patch:
                patch.setattr(Holding, "settle", full)
                patch.setattr(store, "append", note)
                assert await t.deliver(id) is None
            assert Holding.settle is real and t.saved() == [b"held"] and not t.result(id)
            if lost == "record":
                [(key, line)] = intents
                r.store.rewrite("deliveries", key, r.store.read("deliveries", key)[:1])
                r.store.append("intents", key, line)
            r.holds.choose(r.id, t.s_id, None)  # and it needs no permission for it
            again = Peer(r.endpoint, r.store)
            again.held = t.held
            request = t.h[0].room.present(t.s_id, id, r.id)
            reply, _ = await again.pickups.answer(request, t.h[0].id, "relayed", lambda: 0)
            assert reply and hold.outcome(reply["result"]) == "saved" and len(t.asked) == 1

    run(go())


# --- Bytes that break off or are wrong ---


@pytest.mark.parametrize("cut", [100, STRIDE - 5, STRIDE, 2 * STRIDE - 5, 2 * STRIDE + 100, 3 * STRIDE])
def test_it_goes_on_after_a_cut_also_inside_a_tag(tmp_path, monkeypatch, cut):
    async def go():
        async with trio(tmp_path) as t:
            data = os.urandom(3 * B)
            id = await t.hand_off(t.source(data))
            with monkeypatch.context() as patch:
                cut_at(patch, cut)
                assert await t.deliver(id) is None
            assert len(t.r[0].store.read("segments", [t.s_id, "album", "1"])) == 1 + cut // STRIDE
            # The recipient restarts meanwhile. The partial has only what a tag proved.
            t.r[0].pickups = pickup.Pickups(t.r[0])
            [partial] = (tmp_path / "inbox").rglob("*.part")
            assert data.startswith(partial.read_bytes())
            seen = opened_segments(monkeypatch)
            assert await t.deliver(id) == "saved"
            assert seen == [0, 1, 2][cut // STRIDE :]
            assert t.saved() == [data] and [q.accepted_before for q in t.asked] == [False, True]

    run(go())


def test_a_lost_holder_hides_no_refused_save(tmp_path, monkeypatch):
    """The disk may say yes the second time, and the bytes are gone all the same."""
    real, takings = pickup.Taking._take, []

    async def take(self, offset, held):
        takings.append((self, offset))
        return await real(self, offset, held)

    monkeypatch.setattr(pickup.Taking, "_take", take)

    async def go():
        async with trio(tmp_path) as t:
            data = os.urandom(3 * B)
            id = await t.hand_off(t.source(data))
            inbox = tmp_path / "inbox"
            refused = refuse_a_sync(monkeypatch, inbox, lambda: takings[0][0].serving.conn.close(0, b""))
            assert await t.deliver(id) is None
            while t.r[0]._room_held:  # the recipient still waits for its disk
                await asyncio.sleep(0.01)
            # Windows removes no open file, so there an empty one stays.
            assert refused and not any(p.stat().st_size for p in inbox.rglob("*.part"))
            assert await t.deliver(id) == "saved"
            assert [offset for _, offset in takings] == [0, 0] and t.saved() == [data]

    run(go())


def test_a_withdrawal_after_a_cut_leaves_the_partial_to_the_usual_cleanup(tmp_path, monkeypatch):
    async def go():
        async with trio(tmp_path) as t:
            id, r = await t.hand_off(t.source(os.urandom(2 * B))), t.r[0]
            with monkeypatch.context() as patch:
                cut_at(patch, STRIDE)
                assert await t.deliver(id) is None
            r.holds.choose(r.id, t.s_id, None)
            assert await t.deliver(id) == "withdrawn"
            assert not r.store.read("segments", [t.s_id, "album", "1"])
            [partial] = (tmp_path / "inbox").rglob("*.part")
            os.utime(partial, (0, 0))
            r._prune_partials(tmp_path / "inbox")
            assert not t.saved()

    run(go())


@pytest.mark.parametrize("damage", ["flip", "short", "gone", "digests", "other"])
def test_it_never_goes_on_from_a_damaged_partial(tmp_path, monkeypatch, damage):
    async def go():
        async with trio(tmp_path) as t:
            data, r = os.urandom(3 * B), t.r[0]
            id = await t.hand_off(t.source(data))
            with monkeypatch.context() as patch:
                cut_at(patch, 2 * STRIDE)
                assert await t.deliver(id) is None
            [partial] = (tmp_path / "inbox").rglob("*.part")
            key = [t.s_id, "album", "1"]
            if damage == "flip":
                with partial.open("r+b") as f:
                    f.seek(B + 7)
                    f.write(bytes([data[B + 7] ^ 1]))
            elif damage == "short":
                os.truncate(partial, 2 * B - 1)
            elif damage == "gone":
                partial.unlink()
            elif damage == "digests":
                r.store.remove("segments", key)
            else:  # digests of another placement count for nothing
                first, *digests = r.store.read("segments", key)
                r.store.rewrite("segments", key, [first | {"context": "00" * 32}, *digests])
            seen = opened_segments(monkeypatch)
            assert await t.deliver(id) == "saved"
            assert seen == ([1, 2] if damage in ("flip", "short") else [0, 1, 2])
            assert t.saved() == [data]

    run(go())


@pytest.mark.parametrize("where", [3, B + 3, B + 16 + 5, -1])
def test_a_wrong_segment_saves_and_signs_nothing(tmp_path, where):
    async def go():
        async with trio(tmp_path) as t:
            data = os.urandom(2 * B)
            id = await t.hand_off(t.source(data))
            [file] = t.sealed_files()
            raw = bytearray(file.read_bytes())
            raw[where] ^= 1
            good = file.read_bytes()
            file.write_bytes(raw)
            assert await t.deliver(id) == "later"
            assert not t.saved() and not t.result(id) and t.sealed_files() == [file]
            file.write_bytes(good)
            assert await t.deliver(id) == "saved" and t.saved() == [data]

    run(go())


# --- One item, whichever way it comes ---


def test_a_second_holder_brings_no_second_copy(tmp_path, monkeypatch):
    async def go():
        async with trio(tmp_path) as t, device(tmp_path / "h2") as h2:
            h2[0].hold, h2[0].hold_free = yes, lambda: 4 << 30
            h2[0].room.open(Totals(3 << 30, 10))
            path = t.source(b"y" * (B + 5))
            one, two = await t.hand_off(path), await t.hand_off(path, h2)
            assert await t.deliver(one) == "saved"
            seen = opened_segments(monkeypatch)
            assert await t.deliver(two, h2) == "saved"
            assert not seen and len(t.asked) == 1 and len(t.saved()) == 1 and not t.sealed_files(h2)

    run(go())


@pytest.mark.parametrize("same", [True, False])
def test_a_direct_delivery_saved_it_before(tmp_path, monkeypatch, same):
    async def go():
        async with trio(tmp_path) as t:
            path = t.source(b"direct")
            id = await t.hand_off(path)
            if not same:  # the file changed, but neither its size nor its time
                times = path.stat().st_atime_ns, path.stat().st_mtime_ns
                path.write_bytes(b"DIRECT")
                os.utime(path, ns=times)
            r = t.r[0]
            r.ask = lambda offer: asyncio.sleep(0, True)
            r.trust.pin(t.s_id, [], "the sender")
            async with t.sender() as s:
                ours, _ = await meet(s, t.r)
                sent = await ours.push([path], delivery="album")
                assert [i["status"] for i in sent["items"]] == ["saved"]
                await ours.end()
            seen = opened_segments(monkeypatch)
            assert await t.deliver(id) == ("saved" if same else "later")
            assert not seen and not t.asked and len(t.saved()) == 1
            assert bool(t.result(id)) == same and len(t.sealed_files()) == (not same)

    run(go())


def test_a_direct_delivery_after_it_brings_no_second_copy(tmp_path):
    async def go():
        async with trio(tmp_path) as t:
            path = t.source(b"held first")
            assert await t.deliver(await t.hand_off(path)) == "saved"
            r = t.r[0]
            r.ask = lambda offer: pytest.fail("asked again")
            r.trust.pin(t.s_id, [], "the sender")
            async with t.sender() as s:
                ours, _ = await meet(s, t.r)
                sent = await ours.push([path], delivery="album")
                assert [i["status"] for i in sent["items"]] == ["saved"]
                assert (await ours.check("album"))["items"]["1"]["status"] == "saved"
                await ours.end()
            assert t.saved() == [b"held first"]

    run(go())


def test_a_direct_delivery_after_a_cut_pickup(tmp_path, monkeypatch):
    async def go():
        async with trio(tmp_path) as t:
            data = os.urandom(3 * B)
            path, r = t.source(data), t.r[0]
            id = await t.hand_off(path)
            with monkeypatch.context() as patch:
                cut_at(patch, 2 * STRIDE)
                assert await t.deliver(id) is None
            r.ask = lambda offer: asyncio.sleep(0, True)
            r.trust.pin(t.s_id, [], "the sender")
            async with t.sender() as s:
                ours, _ = await meet(s, t.r)
                sent = await ours.push([path], delivery="album")
                assert [i["status"] for i in sent["items"]] == ["saved"]
                await ours.end()
            assert await t.deliver(id) == "saved"
            assert t.saved() == [data] and len(t.asked) == 1

    run(go())


def test_one_attempt_at_an_item_runs_at_a_time(tmp_path, monkeypatch):
    async def go():
        async with trio(tmp_path) as t, device(tmp_path / "h2") as h2:
            h2[0].hold, h2[0].hold_free = yes, lambda: 4 << 30
            h2[0].room.open(Totals(3 << 30, 10))
            path = t.source()
            one, two = await t.hand_off(path), await t.hand_off(path, h2)
            with monkeypatch.context() as patch:
                hangs = stands_still(patch)
                work = asyncio.create_task(t.deliver(one))
                await hangs.wait()
                assert await t.deliver(two, h2) == "later"
                request = t.h[0].room.present(t.s_id, one, t.r[0].id)
                reply, _ = await t.r[0].pickups.answer(request, t.h[0].id, "relayed")
                assert reply and reply["state"] == "later" and len(t.asked) == 1
                work.cancel()
                await asyncio.gather(work, return_exceptions=True)

    run(go())


# --- Several copies of one file ---


@asynccontextmanager
async def copies(tmp_path, data=b"held"):
    """A trio, all its holders with two more, and the ids of the copies that the sender left there."""
    async with trio(tmp_path) as t, device(tmp_path / "h2") as h2, device(tmp_path / "h3") as h3:
        for h in (h2, h3):
            h[0].hold, h[0].hold_free = yes, lambda: 4 << 30
            h[0].room.open(Totals(3 << 30, 10))
        path, holders = t.source(data), (t.h, h2, h3)
        yield t, holders, [await t.hand_off(path, h) for h in holders]


async def sender_has(t):
    async with t.sender() as s:
        return [p["state"] for p in s[0].placements.copies(t.r[0].id, "album", "1").values()]


def test_one_of_three_holders_is_enough(tmp_path, monkeypatch):
    """The sender is off, and the first holder is gone until the file was saved."""

    async def go():
        data = os.urandom(B + 5)
        async with copies(tmp_path, data) as (t, holders, ids):
            assert await sender_has(t) == ["held"] * 3
            assert await t.deliver(ids[1], holders[1]) == "saved"
            seen = opened_segments(monkeypatch)
            assert await t.deliver(ids[2], holders[2]) == "saved"
            assert await t.deliver(ids[0]) == "saved"
            assert not seen and len(t.asked) == 1 and t.saved() == [data]
            assert not any(t.sealed_files(h) for h in holders)

    run(go())


def test_a_holder_lies_and_another_one_has_the_file(tmp_path, monkeypatch):
    """It shows the result of another copy, and then says that it holds something else."""

    async def go():
        async with copies(tmp_path) as (t, holders, ids):
            assert await t.deliver(ids[1], holders[1]) == "saved"
            async with t.sender() as s:
                ours, _ = await meet(s, holders[1])
                assert await ours.settle_hold(ids[1]) == "saved"
                await ours.end()
                result = s[0].placements.all()[ids[1]]["result"]
                answer = t.h[0].room.answer
                for lie in ({"state": "ended", "result": result}, {"sealed_blake3": "ab" * 32}):

                    async def lying(*args, lie=lie, **more):
                        reply, reserved = await answer(*args, **more)
                        return reply | lie, reserved

                    monkeypatch.setattr(t.h[0].room, "answer", lying)
                    ours, _ = await meet(s, t.h)
                    assert await ours.settle_hold(ids[0]) is None
                    await ours.end()
            assert await sender_has(t) == ["held", "saved", "held"]

    run(go())


def test_two_holders_at_once_save_one_file(tmp_path, monkeypatch):
    async def go():
        data = os.urandom(2 * B)
        async with copies(tmp_path, data) as (t, holders, ids):
            with monkeypatch.context() as patch:
                hangs = hangs_after(patch, STRIDE)
                work = asyncio.create_task(t.deliver(ids[0]))
                await hangs.wait()
            assert await t.deliver(ids[1], holders[1]) == "later"
            work.cancel()  # the first one disappears in the middle
            await asyncio.gather(work, return_exceptions=True)
            async with asyncio.timeout(20):
                while (said := await t.deliver(ids[1], holders[1])) == "later":
                    await asyncio.sleep(0.1)
            assert said == "saved" and t.saved() == [data]
            assert [q.accepted_before for q in t.asked] == [False, True]

    run(go())


def test_a_no_counts_for_every_copy(tmp_path):
    async def go():
        async with copies(tmp_path) as (t, holders, ids):
            t.says = "no"
            assert await t.deliver(ids[0]) == "declined"
            t.says, t.r[0].pickups = "yes", pickup.Pickups(t.r[0])
            for h, id in zip(holders[1:], ids[1:], strict=True):
                assert await t.deliver(id, h) == "declined"
                assert hold.outcome(t.result(id)) == "declined" and not t.sealed_files(h)
            assert len(t.asked) == 1 and not t.saved()
            # That was one no and not three, so another file is a question.
            other = await t.hand_off(t.source(name="other.txt"), delivery="other")
            assert await t.deliver(other) == "saved" and len(t.asked) == 2

    run(go())


def test_a_refusal_is_not_signed_if_the_holder_lost_access_while_waiting(tmp_path, monkeypatch):
    async def go():
        async with trio(tmp_path, known=False) as t:
            path, r = t.source(), t.r[0]
            first = await t.hand_off(path, any=True)
            second = await t.hand_off(path, any=True)
            t.says = "no"
            assert await t.deliver(first) == "declined"
            reconcile = r._reconcile

            async def end_access(*args):
                await reconcile(*args)
                r.route_policy = "direct_only"

            monkeypatch.setattr(r, "_reconcile", end_access)
            await t.deliver(second)
            assert r.route_policy == "direct_only" and not t.result(second)

    run(go())


def test_an_unrelated_answer_needs_no_records_lock(tmp_path, monkeypatch):
    holds = Holding(tmp_path)
    holds.choose(R, S, Choice((H,), False, GIB))
    holds.note_answer(S, "d", "one", False)

    def busy():
        raise BlockingIOError

    monkeypatch.setattr(holds.lock, "_open", busy)
    holds.note_answer(S, "d", "other", True)
    holds.note_answer(OTHER, "d", "other", False)


def test_the_notes_of_refused_files_are_few_and_end(tmp_path):
    holds, now = Holding(tmp_path), holding.now_ms()
    holds.note_answer(S, "d", "stranger", False, now)
    assert not holds.has_refused(S, "d", "stranger", now)  # it may use no holder
    holds.choose(R, S, Choice((H,), False, GIB))
    for n in range(holding.REFUSED + 1):
        holds.note_answer(S, "d", str(n), False, now + n)
    assert not holds.has_refused(S, "d", "0", now) and holds.has_refused(S, "d", "1", now)
    assert not holds.has_refused(S, "other", "1", now) and not holds.has_refused(OTHER, "d", "1", now)
    assert not holds.has_refused(S, "d", "1", now + 1 + 30 * DAY)
    holds.note_answer(S, "d", "1", True, now)
    assert not holds.has_refused(S, "d", "1", now) and holds.has_refused(S, "d", "2", now)


def test_a_sender_stops_every_copy_in_one_step(tmp_path):
    async def go():
        async with copies(tmp_path) as (t, holders, ids):
            assert await t.deliver(ids[1], holders[1]) == "saved"
            assert await t.sender_hears(ids[1], "recipient") == "saved"
            async with t.sender() as s:
                assert s[0].placements.stop_copies(t.r[0].id, "other", "1") == 0
                assert s[0].placements.stop_copies(t.r[0].id, "album", "1") == 2
            assert await sender_has(t) == ["stopping", "saved", "stopping"]
            assert await t.sender_hears(ids[0]) == "gone" and not t.sealed_files()
            assert await sender_has(t) == ["gone", "saved", "stopping"]

    run(go())


# --- The person ---


def test_a_no_is_signed_once_and_three_of_them_bring_quiet(tmp_path):
    async def go():
        async with trio(tmp_path) as t:
            t.says = "no"
            ids = [await t.hand_off(t.source(name=f"{n}.txt"), delivery=f"d{n}") for n in range(4)]
            shown = t.h[0].room.present(t.s_id, ids[0], t.r[0].id)
            assert await t.deliver(ids[0]) == "declined"
            result = t.result(ids[0])
            reply, _ = await t.r[0].pickups.answer(shown, t.h[0].id, "relayed")
            assert reply and reply["result"] == result and len(t.asked) == 1
            assert await t.sender_hears(ids[0]) == "declined"
            assert [await t.deliver(id) for id in ids[1:3]] == ["declined"] * 2
            t.says = "yes"
            assert await t.deliver(ids[3]) == "later"
            t.r[0].pickups = pickup.Pickups(t.r[0])  # a restart changes nothing
            assert await t.deliver(ids[3]) == "later" and len(t.asked) == 3
            request, now = t.h[0].room.present(t.s_id, ids[3], t.r[0].id), holding.now_ms()
            for later, state in ((DAY - 600_000, "later"), (DAY - 1, "later")):
                reply, _ = await t.r[0].pickups.answer(request, t.h[0].id, "relayed", lambda: now + later - 60_000)
                assert reply and reply["state"] == state
            assert not t.r[0].holds.declined_out(t.s_id, holding.now_ms() + DAY)

    run(go())


@pytest.mark.parametrize("says", ["later", None, "nonsense"])
def test_not_now_signs_nothing_and_the_file_stays(tmp_path, says):
    async def go():
        async with trio(tmp_path) as t:
            id = await t.hand_off(t.source())
            t.says = says
            if says is None:
                t.r[0].held = None
            assert await t.deliver(id) == "later"
            assert not t.saved() and not t.result(id) and len(t.sealed_files()) == 1
            t.says, t.r[0].held = "yes", t.held
            assert await t.deliver(id) == "saved"

    run(go())


def test_the_app_has_one_question_of_a_sender_at_a_time(tmp_path):
    async def go():
        async with trio(tmp_path) as t:
            ids = [await t.hand_off(t.source(name=f"{n}.txt"), delivery=f"d{n}") for n in range(2)]
            asked, answer = asyncio.Event(), asyncio.Event()

            async def slow(question):
                asked.set()
                await answer.wait()
                return "yes"

            t.r[0].held = slow
            first = asyncio.create_task(t.deliver(ids[0]))
            await asked.wait()
            assert await t.deliver(ids[1]) == "later"
            answer.set()
            assert await first == "saved"
            assert await t.deliver(ids[1]) == "saved"

    run(go())


def test_a_full_disk_asks_nobody(tmp_path):
    async def go():
        async with trio(tmp_path) as t:
            id = await t.hand_off(t.source())
            t.r[0].free = lambda root: 3
            assert await t.deliver(id) == "later"
            assert not t.asked and not t.result(id)
            assert {"event": "declined", "from": t.h[0].id, "reason": "storage_full"} in t.events

    run(go())


def test_a_disk_that_fills_up_during_a_pickup(tmp_path, monkeypatch):
    async def go():
        async with trio(tmp_path) as t:
            data = os.urandom(3 * B)
            id = await t.hand_off(t.source(data))
            written, write_all = [], rules.write_all

            def fills_up(file, part):
                if sum(written) >= B:
                    raise OSError(errno.ENOSPC, "no space left")
                written.append(len(part))
                write_all(file, part)

            with monkeypatch.context() as patch:
                patch.setattr(rules, "write_all", fills_up)
                assert await t.deliver(id) == "later"
            assert written and not t.saved() and not t.result(id)
            assert not list((tmp_path / "inbox").rglob("*.part"))
            assert len(t.sealed_files()) == 1 and await t.sender_hears(id) == "held"
            assert await t.deliver(id) == "saved" and t.saved() == [data]

    run(go())


# --- Stop and deadline ---


@pytest.mark.parametrize("saved", [False, True])
def test_a_stop_during_a_pickup(tmp_path, monkeypatch, saved):
    """The holder ends it, asks once more, and only then says what became of the file."""

    async def go():
        async with trio(tmp_path) as t:
            id = await t.hand_off(t.source())
            hangs = stands_still(monkeypatch, saved)
            work = asyncio.create_task(t.deliver(id))
            await hangs.wait()
            async with t.sender() as s:
                ours, _ = await meet(s, t.h)
                s[0].placements.stop(id)
                assert await ours.settle_hold(id) is None  # `pending`
                with pytest.raises(ValueError):
                    t.h[0].room.present(t.s_id, id, t.r[0].id)
                assert await work == ("saved" if saved else "later")
                assert not t.sealed_files()
                assert await ours.settle_hold(id) == ("saved" if saved else "gone")
                await ours.end()
            assert t.saved() == ([b"held"] if saved else [])

    run(go())


@pytest.mark.parametrize("whose", ["holder", "recipient"])
def test_the_deadline_during_a_pickup(tmp_path, monkeypatch, whose):
    async def go():
        async with trio(tmp_path) as t:
            id = await t.hand_off(t.source())
            hangs = stands_still(monkeypatch)
            work = asyncio.create_task(t.deliver(id))
            await hangs.wait()
            over = holding.now_ms() + 2 * DAY
            monkeypatch.setattr(room if whose == "holder" else pickup, "now_ms", lambda: over)
            if whose == "recipient":
                monkeypatch.setattr(pickup.Pickups.answer, "__defaults__", (lambda: over,))
            # The holder asks once more. The recipient says nothing after its own.
            assert await work == ("later" if whose == "holder" else None)
            assert not t.saved() and not t.result(id)
            assert len(t.sealed_files()) == (whose == "recipient")

    run(go())


def test_a_holder_that_restarts_after_a_stop_has_stopped(tmp_path, monkeypatch):
    async def go():
        async with trio(tmp_path) as t:
            id, h = await t.hand_off(t.source()), t.h[0]
            request = h.room.present(t.s_id, id, t.r[0].id)
            stop = {"op": "stop", "hold_id": id, "sender": t.s_id}
            with h.room.delivering(request) as (path, stops):
                assert h.room._look(stop, h.id, t.s_id, holding.now_ms())["state"] == "pending"
                assert stops.halt() == "cancel" and path.exists()
                with h.room.delivering(request) as (none, _):
                    assert none is None
                again = room.Room(tmp_path / "h")
                assert again._look(stop, h.id, t.s_id, holding.now_ms())["state"] == "stopped"
                assert not path.exists()

    run(go())


# --- What is not taken ---


def test_only_the_offer_that_fits_its_ready_and_only_once(tmp_path, monkeypatch):
    from peerdrop_py.v2.send import Sending

    async def go():
        async with trio(tmp_path, known=False) as t:
            id, r = await t.hand_off(t.source()), t.r[0]
            t.says = "later"
            ours, _ = await meet(t.h, t.r)
            request = t.h[0].room.present(t.s_id, id, r.id)
            size = seal.sealed_bytes(4)

            async def offered(pickup_id=request["pickup_id"], hold_id=id, size=size, transfer=[0]):
                transfer[0] += 1
                item = {"kind": "file", "id": "0", "path": "0", "size": size}
                offer = {"type": "offer", "transfer_id": f"t{transfer[0]}", "delivery_id": pickup_id}
                sending = Sending(t.h[0], offer | {"x-peerdrop-hold": hold_id, "items": [item]}, {}, False)
                await sending.attempt(ours.run_sending(sending))
                return sending.declined

            assert await offered() == "unauthorized"  # nobody asked for it
            assert (await ours._ask_hold(request) or {})["state"] == "ready"
            assert await offered("other") == await offered(hold_id="other") == "unauthorized"
            assert await offered() == "busy" and len(t.asked) == 1
            assert await offered() == "unauthorized"
            assert (await ours._ask_hold(request) or {})["state"] == "ready"
            assert await offered(size=size + 1) == "unauthorized" and len(t.asked) == 1
            assert r._places._strangers  # neither a deferred pickup nor a wrong size earns a place
            await ours.end()

    run(go())


def test_a_holder_takes_only_the_result_of_this_file(tmp_path):
    async def go():
        async with trio(tmp_path) as t:
            id, h, r = await t.hand_off(t.source()), t.h[0], t.r[0]
            request = h.room.present(t.s_id, id, r.id)
            assert h.room.present(t.s_id, id, r.id) == request
            digest = h.room._load()[1][0]["digest"]
            held = {"hold_id": id, "recipient": r.id, "sender": t.s_id, "sealed_blake3": digest}
            reply = {k: request[k] for k in ("op", "hold_id", "sender")} | {"state": "ended"}
            seed = r.store.secret_key()
            for change in ({"hold_id": "other"}, {"sender": OTHER}, {"sealed_blake3": "00" * 32}):
                bad = hold.sign_result(seed, "saved", 1, **held | change)
                assert h.room.presented(request, reply | {"result": bad}) is None
            forged = hold.sign_result(SEED, "saved", 1, **held | {"recipient": R})
            good = hold.sign_result(seed, "saved", 1, **held)
            for bad in (forged, None, good | {"sig": "00" * 64}):
                assert h.room.presented(request, reply | {"result": bad}) is None
            assert h.room.presented(request, reply | {"result": good, "hold_id": "other"}) is None
            assert len(t.sealed_files()) == 1
            assert h.room.presented(request, reply | {"result": good}) == "saved"
            assert not t.sealed_files()
            # The same to every question of the sender, until 30 days after the deadline.
            again, now = room.Room(tmp_path / "h"), holding.now_ms()
            again.trust = h.trust
            for op in ("status", "stop", "commit"):
                asked = {"op": op, "hold_id": id, "sender": t.s_id}
                assert again._look(asked, h.id, t.s_id, now + 30 * DAY)["result"] == good
                assert again._look(asked, h.id, OTHER, now)["state"] == "unknown"
            assert again._look(asked, h.id, t.s_id, now + 32 * DAY)["state"] == "unknown"

    run(go())


@pytest.mark.parametrize("state", ["held", "stopping", "gone", "denied", "declined", "withdrawn", "unconfirmed"])
def test_saved_wins_at_the_sender(tmp_path, state):
    async def go():
        async with trio(tmp_path) as t:
            id, r = await t.hand_off(t.source()), t.r[0]
            sent = Placements(tmp_path / "s")
            held = {"hold_id": id, "recipient": r.id, "sender": t.s_id}
            held["sealed_blake3"] = (sent._read("sent") or {})["placements"][id]["digest"]
            asked = {"op": "status", "hold_id": id, "sender": t.s_id}

            def said(outcome, seed=r.store.secret_key(), **change):
                return asked | {"state": "ended", "result": hold.sign_result(seed, outcome, 1, **held | change)}

            if state in hold.OUTCOMES:
                assert sent.heard(asked, said(state))
            else:
                record = sent._read("sent") or {}
                record["placements"][id]["state"] = state
                sent._write("sent", record)
            assert not sent.heard(asked, said("saved", SEED, recipient=R))
            assert not sent.heard(asked, said("saved", sealed_blake3="00" * 32))
            assert sent.heard(asked, said("saved")) and sent.all()[id]["state"] == "saved"
            for later in (said("declined"), asked | {"state": "dropped"}, asked | {"state": "unknown"}):
                sent.heard(asked, later)
            assert Placements(tmp_path / "s").all()[id]["state"] == "saved"
            assert sent.due(id) is None

    run(go())


# --- The limits and records of the recipient, without a connection ---


class Shown:
    """Requests of holders for one recipient."""

    def __init__(self, home, monkeypatch):
        from python_peer import Peer as _  # noqa: F401  # the adapter's folder is on the path
        from types import SimpleNamespace

        from peerdrop_py.peer import Store

        store = Store(home)
        (home / "key").write_bytes(SEED)
        endpoint = SimpleNamespace(id=lambda: SimpleNamespace(to_bytes=lambda: bytes.fromhex(R)))
        self.peer, self.now, self.clock = Peer(endpoint, store), holding.now_ms(), 1000.0
        monkeypatch.setattr(pickup, "time", SimpleNamespace(monotonic=lambda: self.clock))
        self.permits = {}
        for n in (2, 3):
            seed = bytes([n]) * 32
            sender = hold._public(seed)
            self.peer.holds.choose(R, sender, Choice((H,), True, GIB))
            due = self.peer.holds.due(SEED, R, sender, True, self.now)
            self.permits[sender] = seed, due[-1]["permission"]

    def request(self, id, sender=S, holder=H, days=30):
        seed, permit = self.permits[sender]
        ctx = seal.Context(holder, id, "upload", 16, self.now + days * DAY, permit)
        made = seal._seal(
            seed, ctx, hold.read_permission(permit, R), bytes(32), BytesIO(), BytesIO(), seal.Item("d", "i", "n", None)
        )
        said = {"type": holding.TYPE, "op": "present", "hold_id": id, "sender": sender, "pickup_id": "p"}
        return said | {"permission": permit, **made}

    def ask(self, id, sender=S, holder=H, address="192.0.2.1", at=0, request=None):
        request = request or self.request(id, sender, holder)
        reply, _ = asyncio.run(self.peer.pickups.answer(request, holder, address, lambda: self.now + at))
        return reply and reply["state"]


@pytest.fixture
def shown(tmp_path, monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[1] / "adapters"))
    return Shown(tmp_path, monkeypatch)


def test_eight_placements_of_a_sender_wait_over_all_holders(shown):
    shown.peer.trust.pin(H, [], "a holder")
    for n in range(8):
        holder = hold._public(bytes([20 + n]) * 32)
        assert shown.ask(f"p{n}", holder=holder, address=f"192.0.2.{n}") == "ready"
    assert shown.ask("p8") == "later" and shown.ask("q", OTHER) == "ready"
    shown.clock += pickup.IDLE - 1
    first = hold._public(bytes([20]) * 32)
    assert shown.ask("p0", holder=first) == "ready"  # a repeat is no new byte
    assert shown.ask("p8") == "later"
    shown.clock += 1
    assert shown.ask("p8") == "ready"


def test_sixty_placements_of_a_sender_in_an_hour(shown):
    shown.peer.trust.pin(H, [], "a holder")
    for n in range(60):
        shown.clock += pickup.IDLE
        assert shown.ask(f"p{n}", at=n) == "ready"
    shown.clock += pickup.IDLE
    assert shown.ask("p60", at=61) == "later"
    assert shown.ask("p3", at=61) == "ready"  # it counts once
    assert shown.ask("q", OTHER, at=61) == "ready"
    shown.peer.holds.choose(R, S, None)
    assert shown.ask("p60", at=61) == "later"  # also before it signs that the permission is gone
    assert shown.ask("p60", at=room.HOUR) == "ended"


def test_sixty_requests_of_unknown_holders_from_an_address_in_an_hour(shown):
    request = shown.request("p")
    assert [shown.ask("p", request=request) for _ in range(60)] == ["ready"] * 60
    assert shown.ask("p", request=request) == "later"
    assert shown.ask("p", request=request, address="192.0.2.2") == "ready"
    assert shown.ask("p", request=request, at=room.HOUR) == "ready"
    shown.peer.trust.pin(H, [], "a holder")
    assert shown.ask("p", request=request, address="192.0.2.2") == "ready"


def test_a_clock_that_is_unknown_or_past_the_deadline_signs_nothing(shown):
    shown.peer.trust.pin(H, [], "a holder")
    request = shown.request("p")
    for at in (-shown.now, 30 * DAY, -hold.MAX_AHEAD_MS - 1):
        assert shown.ask("p", request=request, at=at) is None
    shown.peer.holds.choose(R, S, None)
    assert shown.ask("p", request=request, at=30 * DAY) is None
    assert shown.ask("p", request=request) == "ended"
    assert shown.ask("p", request=request, at=-shown.now) == "ended"  # a repeat needs no clock


def test_a_result_that_cannot_be_stored_is_not_sent(shown, monkeypatch):
    shown.peer.trust.pin(H, [], "a holder")
    shown.peer.holds.choose(R, S, None)
    request, write = shown.request("p"), Holding._write

    def full(self, name, record):
        if name.startswith("accepted-"):
            raise OSError("no room")
        write(self, name, record)

    with monkeypatch.context() as patch:
        patch.setattr(Holding, "_write", full)
        assert shown.ask("p", request=request) is None
    assert shown.ask("p", request=request) == "ended"


def test_a_record_goes_30_days_after_its_deadline(shown):
    shown.peer.trust.pin(H, [], "a holder")
    shown.peer.holds.choose(R, S, None)
    kept = shown.peer.holds
    short, long = shown.request("short", days=1), shown.request("long", days=2)
    assert shown.ask("short", request=short) == shown.ask("long", request=long) == "ended"
    kept.forget(0)  # it does not know the time
    kept.forget(shown.now + 31 * DAY - 1)
    assert kept.result(S, "short") and kept.result(S, "long")
    # Whenever it binds another one, and when it starts.
    third = shown.request("third", days=32)
    assert shown.ask("third", request=third, at=31 * DAY + room.HOUR) == "ended"
    assert not kept.result(S, "short") and kept.result(S, "long")
    kept.forget(shown.now + 32 * DAY)
    assert not kept.result(S, "long") and kept.result(S, "third")


def test_it_looks_for_old_records_once_an_hour(shown):
    shown.peer.trust.pin(H, [], "a holder")
    shown.peer.holds.choose(R, S, None)
    kept, day = shown.peer.holds, 31 * DAY
    kept.forget(shown.now + day - 1)
    old = shown.request("old", days=1)
    assert shown.ask("old", request=old) == "ended"  # with a clock that was behind
    kept.forget(shown.now + day - 1)
    for id, at in (("second", day), ("third", day + room.HOUR - 2)):
        assert shown.ask(id, request=shown.request(id, days=40), at=at) == "ended"
        assert kept.result(S, "old")
    assert shown.ask("p", request=shown.request("p", days=40), at=day + room.HOUR) == "ended"
    assert not kept.result(S, "old")


def test_a_clock_that_ran_ahead_once_signs_no_second_result(shown):
    """A pair of sender and `hold_id` gets one result ("At R"). Here the person said no, the clock then
    showed a day more than 30 days after the deadline while another file was bound, and was set right."""
    shown.peer.trust.pin(H, [], "a holder")

    def verified(request):
        evidence = {k: request[k] for k in ("proof", "envelope")}
        return seal.verify(R, H, request["hold_id"], S, request["permission"], evidence)

    def reply(request, at=0):
        return asyncio.run(shown.peer.pickups.answer(request, H, "192.0.2.1", lambda: shown.now + at))[0]

    request, other = shown.request("p", days=1), shown.request("other", days=60)
    assert reply(request)["state"] == "ready"
    first = shown.peer.pickups._settle(verified(request), "declined", shown.now)
    assert reply(request)["result"] == first
    assert reply(other, 32 * DAY)["state"] == "ready"
    retained = shown.peer.pickups._settle(verified(other), "declined", shown.now + 32 * DAY)
    again = reply(request)
    assert again is None or again.get("result") == first  # not `ready`: a second result would follow
    # Another process got this far before the record went.
    for outcome in ("saved", "withdrawn", "declined"):
        with pytest.raises(hold.Invalid):
            shown.peer.pickups._settle(verified(request), outcome, shown.now)
    with pytest.raises(hold.Invalid):
        shown.peer.holds.bind(verified(request), shown.now)
    # Nothing new up to the deadline of the forgotten pair, and after it a new pair works.
    shown.peer.holds.forget(shown.now + 1)  # the stored time never moves back
    new = shown.request("new", days=2)
    assert reply(request, DAY - 1) is None and reply(new, DAY - 1) is None
    assert reply(request, DAY) is None and reply(new, DAY)["state"] == "ready"
    for damaged in (
        "?",
        "{}",
        "null",
        '{"deadline": false}',
        '{"deadline": 1.5}',
        '{"deadline": -1}',
        '{"deadline": 0}',
    ):
        (shown.peer.holds.folder / "forgotten.json").write_text(damaged)
        assert reply(new, DAY) is None  # it can't know whether it forgot a pair
    assert reply(other, -shown.now)["result"] == retained  # a repeat needs no clock


def test_a_right_clock_never_keeps_itself_from_a_pick_up(shown):
    """The record of a file for a day goes on day 31. Its permission lasts 90 days, which must not matter."""
    shown.peer.trust.pin(H, [], "a holder")
    request = shown.request("short", days=1)
    evidence = {k: request[k] for k in ("proof", "envelope")}
    verified = seal.verify(R, H, "short", S, request["permission"], evidence)
    shown.peer.pickups._settle(verified, "declined", shown.now)
    shown.peer.holds.forget(shown.now + 31 * DAY)
    assert not shown.peer.holds.result(S, "short")
    assert shown.ask("next", request=shown.request("next", days=60), at=31 * DAY) == "ready"


def test_noes_from_a_clock_that_was_ahead_bring_no_quiet(shown):
    shown.peer.trust.pin(H, [], "a holder")
    for n, at in enumerate((2 * DAY, 2 * DAY + 1, 2 * DAY + 2, 0, hold.MAX_AHEAD_MS + 1, 1)):
        request = shown.request(f"p{n}")
        evidence = {k: request[k] for k in ("proof", "envelope")}
        verified = seal.verify(R, H, f"p{n}", S, request["permission"], evidence)
        shown.peer.pickups._settle(verified, "declined", shown.now + at)
        assert shown.peer.holds.declined_out(S, shown.now + at) == (n in (2, 5))
        assert not shown.peer.holds.declined_out(S, shown.now)


# --- Several processes on one home ---

ROUNDS, PROCESSES = 6, 4


def test_processes_that_change_one_record_keep_every_change(tmp_path):
    pair_with = [hold._public(bytes([100 + n]) * 32) for n in range(PROCESSES)]
    allow = {"op": "allow"}
    recipient = Holding(tmp_path / "r")
    recipient.choose(R, S, Choice((H,), False, GIB))
    allow["permission"] = recipient.due(SEED, R, S, False)[0]["permission"]
    assert Holding(tmp_path / "home").answer(allow, S, R, True)
    here = Path(__file__).resolve()
    env = os.environ | {"PYTHONPATH": os.pathsep.join([str(here.parent), str(here.parents[1])])}
    args = [sys.executable, str(here), str(tmp_path / "home")]
    running = [subprocess.Popen([*args, str(n)], env=env, stdout=subprocess.PIPE) for n in range(PROCESSES)]
    for one in running:
        assert one.stdout and one.stdout.readline().strip() == b"ready"
    (tmp_path / "home" / "go").touch()
    won = [one.communicate(timeout=40)[0].decode().split() for one in running]
    assert [one.returncode for one in running] == [0] * PROCESSES
    # The recipient's choices are one record, and so are the sender's placements.
    choices = Holding(tmp_path / "home")._given(holding.now_ms())[0]
    assert len(choices) == PROCESSES * ROUNDS
    assert len(Placements(tmp_path / "home").all()) == PROCESSES * ROUNDS
    # One name is paired with one key, whoever was first.
    paired = [p for p in Trust(tmp_path / "home").peers() if p["trust"] == "paired"]
    assert sorted(p["label"] for p in paired) == sorted(f"name {n}" for n in range(ROUNDS))
    assert sum(map(len, won)) == ROUNDS and len(set(pair_with)) == PROCESSES


def _one_process(home: Path, me: int):
    kept, sent, trust = Holding(home), Placements(home), Trust(home)
    print("ready", flush=True)
    while not (home / "go").exists():
        time.sleep(0.001)
    for n in range(ROUNDS):
        other = hold._public(bytes([10 + me * ROUNDS + n]) * 32)
        kept.choose(S, other, Choice((H,), False, GIB))
        assert sent.place(S, H, R, 100, holding.now_ms() + DAY)
        try:
            trust.pin(other, [], "", label=f"name {n}")
            print(n, flush=True)
        except KeyChanged:
            pass


if __name__ == "__main__":
    _one_process(Path(sys.argv[1]), int(sys.argv[2]))
