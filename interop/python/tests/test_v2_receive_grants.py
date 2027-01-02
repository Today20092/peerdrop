"""Receive grants between real peers (extensions/receive-grants.md): a paired device leaves files in one
folder without a question, until something says no."""

import asyncio
import os
import subprocess
import sys
import time
from contextlib import asynccontextmanager
from pathlib import Path

import pytest
from peerdrop_py import peer as peer_module
from peerdrop_py.rules import Lost
from peerdrop_py.v2 import bao, capability, code, frames, receive, route, session, trust
from peerdrop_py.v2.pull import fetch
from peerdrop_py.v2.send import push
from test_peer import run, statuses
from test_v2_direct_first import direct, lets_in
from test_v2_pair import Device, until
from test_v2_pickup import trio


@pytest.fixture(autouse=True)
def home(tmp_path, monkeypatch):
    """Else the folder of the tests may be below a name that no grant takes."""
    (tmp_path / "me").mkdir()
    for name in "HOME", "USERPROFILE":
        monkeypatch.setenv(name, str(tmp_path / "me"))
    monkeypatch.setattr(trust, "_account_home", lambda: None)


@asynccontextmanager
async def granted(tmp_path, ends="never", **limits):
    """A host that lets a paired guest leave files in `drop`, and asks its person about all else."""
    host, guest = [await Device(n, tmp_path / n).start() for n in ("host", "guest")]
    host.drop, host.events = tmp_path / "me" / "drop", []
    host.drop.mkdir()
    host.peer.receive_grants, host.peer.report = True, host.events.append
    host.peer.trust.pin(guest.peer.id, [], "guest")
    host.grants = host.peer.trust.grants
    host.grants.set(must_stay_free=0)
    host.grants.make(guest.peer.id, host.drop, ends, **limits)
    try:
        yield host, guest
    finally:
        await guest.stop()
        await host.stop()


def source(tmp_path, name="a.txt", data=b"hello"):
    file = tmp_path / "src" / name
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_bytes(data)
    return file


def dropped(host):
    """What is in the folder of the grant, unfinished files too."""
    return {f.relative_to(host.drop).as_posix(): f.read_bytes() for f in host.drop.rglob("*") if f.is_file()}


def why(host):
    return [offer.get("not_covered") for offer in host.asked]


def uses(host, guest):
    return host.grants._uses(guest.peer.id)["uses"]


def runs(host):
    return list(host.grants.folder.glob("run-*"))


class Stuck:
    """A stream that stops after some bytes, until `go` is set."""

    def __init__(self, stream, reached, go):
        self._stream, self._reached, self._go, self._left = stream, reached, go, 100_000

    async def read(self, n):
        if self._left <= 0:
            self._reached.set()
            await self._go.wait()
        data = await self._stream.read(n)
        self._left -= len(data)
        return data

    def __getattr__(self, name):
        return getattr(self._stream, name)


def sticks(monkeypatch, name="big.bin"):
    """Files of this name hang in the middle. The first event tells when, the second lets them go on."""
    reached, go, take = asyncio.Event(), asyncio.Event(), receive.Serving._take

    async def stuck(self, inc, item, header, stream, board):
        stream = Stuck(stream, reached, go) if item["path"] == name else stream
        return await take(self, inc, item, header, stream, board)

    monkeypatch.setattr(receive.Serving, "_take", stuck)
    return reached, go


async def reaches(what, sending, done=None):
    """Wait for the push itself or a step along the way. A lost connection is a result of push."""
    deadline = asyncio.timeout(20)
    try:
        async with deadline:
            if done is None:
                await sending
                return
            while not done():
                if sending.done():
                    pytest.fail(f"push ended before {what}: {sending.result()}")
                await asyncio.sleep(0.01)
    except TimeoutError:
        if not deadline.expired():
            raise
        pytest.fail(f"waited 20 s for {what}")


def not_local(monkeypatch):
    monkeypatch.setattr(route, "kind", lambda address, is_ip: "other_direct")


def test_covered_and_not_asked(tmp_path, monkeypatch):
    marked, mark = [], peer_module.mark

    def record(file):
        marked.append(file.read_bytes())
        return mark(file)

    monkeypatch.setattr(peer_module, "mark", record)

    async def go():
        async with granted(tmp_path) as (host, guest):
            folder = source(tmp_path, "trip/a.txt").parent
            source(tmp_path, "trip/in/b.txt", b"deep")
            assert statuses(await push(guest.peer, host.link, [folder])) == {"saved"}
            assert dropped(host) == {"trip/a.txt": b"hello", "trip/in/b.txt": b"deep"}
            assert sorted(marked) == [b"deep", b"hello"]
            if os.name != "nt":
                assert all(not f.stat().st_mode & 0o111 for f in host.drop.rglob("*.txt"))
            assert not host.asked and not host.files() and not runs(host)
            [told] = [e for e in host.events if e["event"] == "accepted_by_grant"]
            [end] = [e for e in host.events if e["event"] == "received"]
            assert told["from"] == guest.peer.id and told["into"] == end["into"] == str(host.drop.resolve())
            [use] = uses(host, guest)
            assert use["bytes"] == 9
            # A proof-only retry needs no ordinary inbox either.
            again = await push(guest.peer, host.link, [folder], delivery=use["delivery"])
            assert statuses(again) == {"saved"} and not host.peer.inbox.exists()
            assert not host.asked and uses(host, guest) == [use]

    run(go())


def test_it_replaces_nothing_and_passes_no_link_inside(tmp_path):
    async def go():
        async with granted(tmp_path) as (host, guest):
            (host.drop / "a.txt").write_bytes(b"mine")
            away = tmp_path / "away"
            away.mkdir()
            try:
                (host.drop / "trip").symlink_to(away, target_is_directory=True)
            except OSError:
                pytest.skip("this account may not make links")
            sent = [source(tmp_path), source(tmp_path, "trip/b.txt").parent]
            assert statuses(await push(guest.peer, host.link, sent)) == {"saved"}
            assert (host.drop / "a.txt").read_bytes() == b"mine" and not list(away.iterdir())
            assert sorted(f.read_bytes() for f in host.drop.rglob("*.txt")) == [b"hello", b"hello", b"mine"]
            assert not host.asked

    run(go())


@pytest.mark.parametrize(
    "what", ["off", "file_size", "content", "folder", "free_space", "at_once", "unreadable", "paused", "revoked"]
)
def test_not_covered_asks_and_says_why(tmp_path, what):
    async def go():
        async with granted(tmp_path, file_size=5) as (host, guest):
            sent, held = source(tmp_path), None
            if what == "off":
                host.peer.receive_grants = False
            elif what == "file_size":
                sent = source(tmp_path, data=b"longer")
            elif what == "content":
                (sent := tmp_path / "empty").mkdir()
            elif what == "folder":
                host.drop.rename(tmp_path / "me" / "moved")
                host.drop.mkdir()
            elif what == "free_space":
                host.peer.free = lambda root: 2**64  # the system does not say
            elif what == "at_once":
                other = trust.Grants(host.peer.store.home, host.peer.trust)
                asked = trust.Asked("d1", [], 0, True, True, "nobody", True, lambda _: 1, lambda _: 0)
                held = trust.Running(other, guest.peer.id, {}, trust.Folder(host.drop.resolve()), asked)
            elif what == "unreadable":
                (host.grants.folder / f"uses-{guest.peer.id}.json").unlink()
            elif what == "paused":
                host.grants.pause()
            else:
                host.grants.revoke(guest.peer.id)
            assert statuses(await push(guest.peer, host.link, [sent], delivery="d1")) == {"saved"}
            assert why(host) == [None if what == "off" else what]
            assert not dropped(host) and len(list((host.home / "in").iterdir())) == 1
            if held:
                held.release()
            # A no is for that offer alone, and the sender hears nothing else than without a grant.
            host.to_offers = "no"
            if what == "file_size":
                assert (await push(guest.peer, host.link, [sent]))["declined"] == "user_declined"
                assert statuses(await push(guest.peer, host.link, [source(tmp_path)])) == {"saved"}

    run(go())


def test_the_last_use_goes_to_one_of_two(tmp_path, monkeypatch):
    async def go():
        async with granted(tmp_path, daily_deliveries=1) as (host, guest):
            files = [source(tmp_path, f"{n}.txt") for n in range(2)]
            out = await asyncio.gather(*(push(guest.peer, host.link, [file]) for file in files))
            assert [statuses(one) for one in out] == [{"saved"}] * 2
            assert why(host) == ["daily_deliveries"] and len(dropped(host)) == len(host.files()) == 1

    run(go())


@pytest.mark.parametrize("way", ["token", "code", "fetch", "v1"])
def test_other_ways_in_never_look_at_it(tmp_path, monkeypatch, way):
    def looked(*_):
        raise AssertionError("a grant was looked at")

    monkeypatch.setattr(trust.Grants, "take", looked)

    async def go():
        async with granted(tmp_path, routes="anywhere") as (host, guest):
            if way == "token":
                await push(guest.peer, host.peer.issue("push", host.home / "in"), [source(tmp_path)])
            elif way == "code":
                host.peer.short_code = True
                by = host.peer.codes.open(capability.X_SHORT_CODE, 60)
                assert statuses(await push(guest.peer, host.link, [source(tmp_path)], code=by)) == {"saved"}
            elif way == "v1":
                host.peer.contacts_only = False
                await guest.peer.push(host.link, [source(tmp_path)])
            else:
                guest.peer.trust.pin(host.peer.id, [], "host")
                link = guest.peer.issue("pull", source(tmp_path))
                await fetch(host.peer, link, host.home / "in")
            assert len(host.asked) == (way != "fetch") and not any(why(host))
            assert len(host.files()) == 1 and not dropped(host)

    run(go())


def test_what_a_holder_brings_never_looks_at_it(tmp_path, monkeypatch):
    def looked(*_):
        raise AssertionError("a grant was looked at")

    monkeypatch.setattr(trust.Grants, "take", looked)

    async def go():
        async with trio(tmp_path) as t:
            id = await t.hand_off(t.source())
            recipient, drop = t.r[0], tmp_path / "me" / "drop"
            drop.mkdir()
            recipient.receive_grants = True
            recipient.trust.pin(t.s_id, [], "sender")
            recipient.trust.grants.make(t.s_id, drop, "never", routes="anywhere")
            await t.deliver(id)
            assert len(t.asked) == 1 and t.saved() == [b"held"] and not list(drop.iterdir())

    run(go())


@pytest.mark.parametrize("how", ["revoked", "paused", "replaced", "ended", "unreadable", "unpaired"])
def test_it_stops_what_runs(tmp_path, monkeypatch, how):
    """What was saved stays, unfinished files go, and the rest is asked about."""

    async def go():
        reached, more = sticks(monkeypatch)
        async with granted(tmp_path) as (host, guest):
            id = guest.peer.id
            files = [source(tmp_path), source(tmp_path, "big.bin", os.urandom(2_000_000))]
            sending = asyncio.create_task(push(guest.peer, host.link, files, delivery="d1"))
            await asyncio.wait_for(reached.wait(), 20)
            await until(lambda: (host.drop / "a.txt").exists())
            assert len(runs(host)) == 1
            began = time.monotonic()
            if how == "revoked":
                host.grants.revoke(id)
            elif how == "paused":
                host.grants.pause()
            elif how == "replaced":
                host.grants.make(id, host.drop, "never")
            elif how == "ended":
                grant = host.grants._read(f"grant-{id}")
                host.grants._write(f"grant-{id}", grant | {"ends": trust._now() - 1})
            elif how == "unreadable":
                (host.grants.folder / f"grant-{id}.json").write_text("{", "utf-8")
            else:
                assert host.peer.trust.unpair(id)
            out = await asyncio.wait_for(sending, 20)
            assert time.monotonic() - began < 5
            assert sorted(r["status"] for r in out["items"]) == ["cancelled", "saved"]
            assert dropped(host) == {"a.txt": b"hello"} and not host.asked and not runs(host)
            assert len(uses(host, guest)) == 1  # a delivery that is cancelled keeps its cost
            if how == "ended":  # noted, so that no clock undoes it
                assert host.grants._read(f"grant-{id}")["ended"]
            if how == "unpaired":
                assert host.grants._read(f"grant-{id}")["revoked"]
                return
            more.set()
            host.to_offers = "no"
            again = await push(guest.peer, host.link, files, delivery="d1")
            if how != "replaced":  # the new grant covers the same delivery
                assert again["declined"] == "user_declined"
                assert why(host) == [how]

    run(go())


@pytest.mark.parametrize("how", ["revoked", "unpaired", "not_local", "free_space", "folder", "clock", "file_size"])
def test_it_ends_just_before_accept(tmp_path, monkeypatch, how):
    """The use is given back, and the person is asked about this same offer. Nobody is, if the pairing
    ended."""

    async def go():
        async with granted(tmp_path) as (host, guest):
            fits, counted = host.peer._fits, []

            def ends(root, held):
                if not counted:
                    counted.extend(uses(host, guest))
                    if how == "not_local":
                        not_local(monkeypatch)
                    elif how == "folder":
                        host.grants.states.append(host.drop)  # one that no grant takes any more
                    elif how == "clock":
                        now = trust._now() - 1000
                        monkeypatch.setattr(trust, "_now", lambda: now)
                    elif how == "file_size":  # a new grant, which does not cover it either
                        host.grants.make(guest.peer.id, host.drop, "never", file_size=1)
                    elif how == "free_space":
                        host.peer.free = lambda path: 0 if path.samefile(host.drop) else 100
                    else:
                        end = host.grants.revoke if how == "revoked" else host.peer.trust.unpair
                        end(guest.peer.id)
                return fits(root, held)

            host.peer._fits = ends
            out = await push(guest.peer, host.link, [source(tmp_path)])
            assert len(counted) == 1 and not uses(host, guest) and not dropped(host) and not runs(host)
            if how == "unpaired":
                assert out["declined"] == "unauthorized" and not host.asked and not host.files()
            else:
                assert statuses(out) == {"saved"} and why(host) == [how] and len(host.files()) == 1

    run(go())


@pytest.mark.parametrize("short", [0, 1])
def test_ranges_leave_room_for_the_verification_file(tmp_path, short):
    async def go():
        async with granted(tmp_path) as (host, guest):
            size = bao.GROUP + 1
            host.grants.set(must_stay_free=100)
            host.peer.free = lambda _: 100 + size + bao.outboard_len(size) - short
            out = await push(guest.peer, host.link, [source(tmp_path, data=b"a" * size)], digests=True)
            assert statuses(out) == {"saved"}
            assert why(host) == (["free_space"] if short else [])
            assert [use["bytes"] for use in uses(host, guest)] == ([] if short else [size])

    run(go())


def test_space_drops_below_the_floor_before_accept(tmp_path):
    async def go():
        async with granted(tmp_path) as (host, guest):
            host.grants.set(must_stay_free=100)
            free = iter([105, 105])  # for the look, and for the reservation
            host.peer.free = lambda _: next(free, 104)
            out = await push(guest.peer, host.link, [source(tmp_path)])
            assert statuses(out) == {"saved"} and why(host) == ["free_space"]
            assert not uses(host, guest) and not dropped(host)

    run(go())


def test_a_missing_grant_folder_is_not_created_to_ask(tmp_path):
    async def go():
        async with granted(tmp_path) as (host, guest):
            host.peer.inbox, host.to_offers = host.drop, "no"
            host.drop.rmdir()
            out = await push(guest.peer, host.link, [source(tmp_path)])
            assert out["declined"] == "user_declined" and why(host) == ["folder"]
            assert not host.drop.exists()

    run(go())


def test_a_decline_before_accept_gives_the_use_back(tmp_path):
    async def go():
        async with granted(tmp_path) as (host, guest):
            host.peer.max_bytes = 1
            assert (await push(guest.peer, host.link, [source(tmp_path)]))["declined"] == "too_large"
            assert not uses(host, guest) and not host.asked

    run(go())


def test_a_grant_that_cannot_accept_keeps_the_refusal_for_other_copies(tmp_path):
    async def go():
        async with trio(tmp_path) as t:
            path, recipient = t.source(), t.r[0]
            first, second = await t.hand_off(path), await t.hand_off(path)
            t.says = "no"
            assert await t.deliver(first) == "declined"
            drop = tmp_path / "me" / "drop"
            drop.mkdir()
            recipient.receive_grants = True
            asked = lets_in(t)
            recipient.trust.grants.make(t.s_id, drop, "never")
            recipient.max_bytes = 1
            async with t.sender() as s:
                result = await direct(t, s, path)
                assert result["declined"] == "too_large" and not asked
            recipient.max_bytes, t.says = None, "yes"
            assert await t.deliver(second) == "declined" and len(t.asked) == 1
            async with t.sender() as s:
                assert statuses(await direct(t, s, path)) == {"saved"} and not asked
            assert not recipient.holds._read(f"refused-{t.s_id}")["files"]

    run(go())


def test_a_record_that_cannot_be_written_costs_no_use(tmp_path, monkeypatch):
    async def go():
        async with granted(tmp_path) as (host, guest):
            guest.peer.attempts, append = 1, host.peer.store.append

            def full(kind, *rest):
                if kind == "deliveries":
                    raise OSError("the disk is full")
                return append(kind, *rest)

            with monkeypatch.context() as m:
                m.setattr(host.peer.store, "append", full)
                m.setattr(host.peer.store, "begin", full)
                out = await push(guest.peer, host.link, [source(tmp_path)], delivery="d1")
            assert statuses(out) != {"saved"} and not dropped(host) and not host.asked
            assert not uses(host, guest) and not runs(host)
            assert "accepted_by_grant" not in [event.get("event") for event in host.events]
            out = await push(guest.peer, host.link, [source(tmp_path)], delivery="d1")
            assert statuses(out) == {"saved"} and len(uses(host, guest)) == 1

    run(go())


def test_waiting_for_the_end_cancels_a_stalled_push(monkeypatch):
    async def go():
        sending = asyncio.create_task(asyncio.Event().wait())
        timeout = asyncio.timeout
        monkeypatch.setattr(asyncio, "timeout", lambda _: timeout(0))
        with pytest.raises(pytest.fail.Exception, match="waited 20 s for the end"):
            await reaches("the end", sending)
        assert sending.cancelled()

    run(go())


def test_a_persons_yes_ends_the_grant_for_that_delivery(tmp_path, monkeypatch):
    async def go():
        async with granted(tmp_path) as (host, guest):
            reached, more = sticks(monkeypatch)
            files = [source(tmp_path), source(tmp_path, "big.bin", os.urandom(2_000_000))]
            sending = asyncio.create_task(push(guest.peer, host.link, files, delivery="d1"))
            await reaches("the middle of big.bin", sending, reached.is_set)
            host.grants.pause()
            await reaches("the end of the paused delivery", sending)
            # The person takes nothing of the rest but says yes: a file fails, as it hangs again.
            second = asyncio.create_task(push(guest.peer, host.link, files, delivery="d1"))
            await reaches("the question to the person", second, lambda: host.asked)
            parts = host.home.glob
            await reaches("one unfinished file", second, lambda: len(list(parts("in/**/*.part"))) == 1)
            host.peer.cancel()
            await reaches("the end of the cancelled delivery", second)
            host.peer.cancelled.clear()
            more.set()
            host.grants.pause(False)
            await host.stop()
            await host.start()
            host.peer.receive_grants = True
            assert statuses(await push(guest.peer, host.link, files, delivery="d1")) == {"saved"}
            assert why(host) == ["paused", "asked_before"]
            assert dropped(host) == {"a.txt": b"hello"}
            # Another delivery is covered as before.
            assert statuses(await push(guest.peer, host.link, [files[0]], delivery="d2")) == {"saved"}
            assert len(host.asked) == 2

    run(go())


@pytest.mark.parametrize("how", ["paused", "revoked", "ended", "unpaired"])
@pytest.mark.parametrize("blocked", ["progress", "cancel"])
def test_each_way_to_stop_ends_a_running_delivery(tmp_path, monkeypatch, how, blocked):
    """The bytes end with the grant (G6), also while a write on stream 0 waits for a sender that gives no room."""
    monkeypatch.setattr(frames, "LAST_WORD", 2)
    waits, say, take = asyncio.Event(), session.Control.say, receive.Serving._take
    left = []  # what was there when the blocked write was given up

    class Slow:
        def __init__(self, stream):
            self._stream = stream

        async def read(self, n):
            await asyncio.sleep(0.02)
            return await self._stream.read(min(n, 1000))

        def __getattr__(self, name):
            return getattr(self._stream, name)

    async def slowly(self, inc, item, header, stream, board):
        return await take(self, inc, item, header, Slow(stream), board)

    async def go():
        async with granted(tmp_path, ends) as (host, guest):

            async def stuck(self, message):
                if message["type"] == blocked:
                    self.writing = True
                    waits.set()
                    try:
                        await asyncio.Event().wait()
                    finally:
                        left.append(dropped(host))
                await say(self, message)

            monkeypatch.setattr(session.Control, "say", stuck)
            monkeypatch.setattr(receive.Serving, "_take", slowly)
            file = source(tmp_path, "big.bin", os.urandom(2_000_000))  # it takes at least 40 s
            sending = asyncio.create_task(push(guest.peer, host.link, [file], delivery="d1"))
            await until(lambda: any(dropped(host).values()))
            if blocked == "progress":
                await asyncio.wait_for(waits.wait(), 20)
            if how == "paused":
                host.grants.pause()
            elif how == "revoked":
                host.grants.revoke(guest.peer.id)
            elif how == "unpaired":
                host.peer.trust.unpair(guest.peer.id)
            else:
                monkeypatch.setattr(trust, "_now", lambda: ends + 1)
            await asyncio.wait_for(sending, 60)
            assert left == [{}]  # so the file ended first
            assert not dropped(host) and not runs(host)

    ends = trust._now() + 60_000
    run(go())


@pytest.mark.parametrize("files", [False, True])
def test_no_folder_is_made_once_the_device_is_unpaired(tmp_path, monkeypatch, files):
    """`accept` may wait for room until long after. No grant covers a folder: the person said yes."""
    say = session.Control.say

    async def go():
        async with granted(tmp_path) as (host, guest):

            async def late(self, message):
                if message["type"] == "accept":
                    host.peer.trust.unpair(guest.peer.id)
                await say(self, message)

            monkeypatch.setattr(session.Control, "say", late)
            (tmp_path / "src" / "trip" / "empty").mkdir(parents=True)
            if files:
                source(tmp_path, "trip/a.txt")
            out = await push(guest.peer, host.link, [tmp_path / "src" / "trip"], delivery="d1")
            assert statuses(out) == {"cancelled"}
            assert not (host.home / "in" / "trip").exists()

    run(go())


def test_a_session_that_ends_leaves_no_word_behind(tmp_path, monkeypatch):
    """The task that tells how far it is ends with its delivery."""
    say, waits, room, ended = session.Control.say, asyncio.Event(), asyncio.Event(), []
    receive_, receiving = receive.Serving._receive, []

    async def stuck(self, message):
        if message["type"] == "progress":
            waits.set()
            try:
                await room.wait()
            finally:
                ended.append(message)
        await say(self, message)

    async def receives(self, *rest):
        receiving.append(asyncio.current_task())
        return await receive_(self, *rest)

    async def slowly(self, inc, item, header, stream, board):
        board.moved(item["id"], 1)
        await asyncio.Event().wait()

    async def go():
        async with granted(tmp_path) as (host, guest):
            monkeypatch.setattr(session.Control, "say", stuck)
            monkeypatch.setattr(receive.Serving, "_take", slowly)
            monkeypatch.setattr(receive.Serving, "_receive", receives)
            sending = asyncio.create_task(push(guest.peer, host.link, [source(tmp_path)], delivery="d1"))
            await asyncio.wait_for(waits.wait(), 20)
            receiving[0].cancel()
            await asyncio.wait(receiving[:1], timeout=5)
            await asyncio.sleep(0)
            assert ended
            sending.cancel()
            await asyncio.gather(sending, return_exceptions=True)

    run(go())


def test_nothing_follows_half_a_frame():
    """Behind a write that was given up, any other frame is garbage."""
    wrote = []

    class Stream:
        async def write_all(self, data):
            wrote.append(data)
            await asyncio.Event().wait()

    class Both:
        def send(self):
            return Stream()

        def recv(self):
            return None

    async def go():
        control = session.Control(Both())
        cancel = {"type": "cancel", "transfer_id": "t", "reason": "user_cancelled"}
        with pytest.raises(TimeoutError):
            async with asyncio.timeout(0.05):
                await control.say(cancel)
        with pytest.raises(Lost):
            async with asyncio.timeout(0.05):
                await control.say(cancel)
        assert len(wrote) == 1

    run(go())


def test_restart_and_a_free_retry(tmp_path, monkeypatch):
    """The grant, its uses and the record of the delivery are on disk. The rest of a delivery that broke
    off costs nothing."""

    async def go():
        async with granted(tmp_path, daily_deliveries=1) as (host, guest):
            reached, more = sticks(monkeypatch)
            files = [source(tmp_path), source(tmp_path, "big.bin", os.urandom(2_000_000))]
            guest.peer.attempts = 1
            sending = asyncio.create_task(push(guest.peer, host.link, files, delivery="d1"))
            await asyncio.wait_for(reached.wait(), 20)
            await until(lambda: (host.drop / "a.txt").exists())
            sending.cancel()
            await asyncio.gather(sending, return_exceptions=True)
            await host.stop()
            more.set()
            guest.peer.attempts = 6
            await host.start()
            host.peer.receive_grants, host.grants = True, host.peer.trust.grants
            assert statuses(await push(guest.peer, host.link, files, delivery="d1")) == {"saved"}
            assert not host.asked and len(uses(host, guest)) == 1
            assert dropped(host) == {f.name: f.read_bytes() for f in files}
            assert statuses(await push(guest.peer, host.link, [files[0]], delivery="d2")) == {"saved"}
            assert why(host) == ["daily_deliveries"]

    run(go())


def test_switched_off_what_runs_goes_on(tmp_path, monkeypatch):
    """The switch is for new offers (G1)."""

    async def go():
        async with granted(tmp_path) as (host, guest):
            reached, more = sticks(monkeypatch)
            file = source(tmp_path, "big.bin", os.urandom(2_000_000))
            sending = asyncio.create_task(push(guest.peer, host.link, [file], delivery="d1"))
            await asyncio.wait_for(reached.wait(), 20)
            host.peer.receive_grants = False
            await asyncio.sleep(1.5)  # it looks twice a second
            assert runs(host) and not sending.done()
            more.set()
            assert statuses(await asyncio.wait_for(sending, 20)) == {"saved"}
            assert dropped(host) == {"big.bin": file.read_bytes()} and not host.asked

    run(go())


@pytest.mark.parametrize("how", ["revoked", "paused"])
def test_it_ends_while_both_are_away(tmp_path, monkeypatch, how):
    """The next start reads what was changed meanwhile, and the sender hears nothing of it. Only a state
    folder from before brings the grant back (G6)."""

    async def go():
        async with granted(tmp_path) as (host, guest):
            reached, more = sticks(monkeypatch)
            files = [source(tmp_path), source(tmp_path, "big.bin", os.urandom(2_000_000))]
            guest.peer.attempts = 1
            sending = asyncio.create_task(push(guest.peer, host.link, files, delivery="d1"))
            await asyncio.wait_for(reached.wait(), 20)
            await until(lambda: (host.drop / "a.txt").exists())
            sending.cancel()
            await asyncio.gather(sending, return_exceptions=True)
            await host.stop()
            more.set()
            grant = host.grants.folder / f"grant-{guest.peer.id}.json"
            before = grant.read_bytes()
            meanwhile = trust.Trust(host.peer.store.home).grants
            meanwhile.revoke(guest.peer.id) if how == "revoked" else meanwhile.pause()

            guest.peer.attempts, host.to_offers = 6, "no"
            await host.start()
            host.peer.receive_grants, host.grants = True, host.peer.trust.grants
            out = await push(guest.peer, host.link, files, delivery="d1")
            assert out["declined"] == "user_declined" and why(host) == [how]
            assert "big.bin" not in dropped(host)

            grant.write_bytes(before) if how == "revoked" else host.grants.pause(False)
            assert statuses(await push(guest.peer, host.link, files, delivery="d1")) == {"saved"}
            assert why(host) == [how]

    run(go())


def test_a_lock_that_is_never_free_stops_what_runs(tmp_path, monkeypatch):
    """Another program keeps the lock of the store (G5), so nobody can tell whether the grant stands."""

    async def go():
        async with granted(tmp_path) as (host, guest):
            reached, _ = sticks(monkeypatch)
            monkeypatch.setattr(code, "PATIENCE", 0.2)
            file = source(tmp_path, "big.bin", os.urandom(2_000_000))
            sending = asyncio.create_task(push(guest.peer, host.link, [file], delivery="d1"))
            await asyncio.wait_for(reached.wait(), 20)
            await until(lambda: (held := code.claim(host.grants.lock.file)) and locks.append(held) is None)
            try:
                assert statuses(await asyncio.wait_for(sending, 20)) == {"cancelled"}
                with pytest.raises(OSError):  # the person hears that nothing was changed
                    host.grants.revoke(guest.peer.id)
            finally:
                code.release(locks.pop())
            assert not dropped(host) and not host.asked
            assert not host.grants._read(f"grant-{guest.peer.id}")["revoked"]

    locks: list[int] = []
    run(go())


def test_a_crash_after_the_save_finds_the_file_in_its_real_folder(tmp_path, monkeypatch):
    async def go():
        async with granted(tmp_path) as (host, guest):
            noted = []
            append = host.peer.store.append

            def note(kind, key, value):
                if kind == "intents":
                    noted.append(value["path"])
                append(kind, key, value)

            monkeypatch.setattr(host.peer.store, "append", note)
            await push(guest.peer, host.link, [source(tmp_path)])
            assert noted == [str(host.drop.resolve() / "a.txt")]

    run(go())


@pytest.mark.parametrize("pause", [True, False])
def test_the_last_local_path_goes(tmp_path, monkeypatch, pause):
    """It pauses, or closes the connection. The bytes never go on over another path."""

    async def go():
        reached, more = sticks(monkeypatch)
        async with granted(tmp_path) as (host, guest):
            if not pause:
                has = receive.Control.has
                monkeypatch.setattr(receive.Control, "has", lambda self, name: name != "pause" and has(self, name))
            guest.peer.attempts = 1
            file = source(tmp_path, "big.bin", os.urandom(2_000_000))
            sending = asyncio.create_task(push(guest.peer, host.link, [file], delivery="d1"))
            await asyncio.wait_for(reached.wait(), 20)
            with monkeypatch.context() as away:
                not_local(away)
                [out] = await asyncio.wait_for(asyncio.gather(sending, return_exceptions=True), 30)
                if pause:
                    assert statuses(out) == {"paused"}
                else:
                    assert isinstance(out, dict) and out["error"] == "connection_lost"
                await until(lambda: not runs(host))
                assert not (host.drop / "big.bin").exists() and not host.asked
            more.set()
            guest.peer.attempts = 6
            assert statuses(await push(guest.peer, host.link, [file], delivery="d1")) == {"saved"}
            assert not host.asked and len(uses(host, guest)) == 1

    run(go())


def test_anywhere_needs_no_local_path_even_while_writing(tmp_path, monkeypatch):
    async def go():
        reached, more = sticks(monkeypatch)
        async with granted(tmp_path, routes="anywhere") as (host, guest):
            not_local(monkeypatch)
            file = source(tmp_path, "big.bin", os.urandom(2_000_000))
            sending = asyncio.create_task(push(guest.peer, host.link, [file]))
            await asyncio.wait_for(reached.wait(), 20)
            await asyncio.sleep(0.3)  # let the path watcher check while the stream waits
            more.set()
            assert statuses(await asyncio.wait_for(sending, 20)) == {"saved"}
            assert not host.asked and dropped(host) == {file.name: file.read_bytes()}

    run(go())


@pytest.mark.parametrize("policy", ["auto", "local_only"])
def test_anywhere_never_widens_the_route_policy(tmp_path, monkeypatch, policy):
    monkeypatch.setattr(peer_module, "LOCAL_PATH", 0.3)
    not_local(monkeypatch)

    async def go():
        async with granted(tmp_path, routes="anywhere") as (host, guest):
            # This peer cannot promise `local_only` to others. Its check of a path is the same.
            host.peer.route_policy = policy
            out = await asyncio.wait_for(push(guest.peer, host.link, [source(tmp_path)]), 30)
            taken = policy == "auto"
            assert (statuses(out) == {"saved"}) is taken, out
            assert len(dropped(host)) == len(uses(host, guest)) == taken and not host.asked

    run(go())


@pytest.mark.skipif(os.name == "nt", reason="Windows has no execute bits")
@pytest.mark.parametrize("routes", ["local", "anywhere"])
def test_an_execute_bit_is_asked_about(tmp_path, monkeypatch, routes):
    """Nobody gets a program onto this disk unasked (G3). With `x-exec-mode` off the bit never arrives."""

    async def go():
        async with granted(tmp_path, routes=routes) as (host, guest):
            if routes == "anywhere":
                not_local(monkeypatch)
            guest.peer.metadata = {capability.X_EXEC_MODE}
            for name, on in ("off", False), ("on", True):
                host.peer.metadata = {capability.X_EXEC_MODE} if on else set()
                script = source(tmp_path, name)
                script.chmod(0o755)
                assert statuses(await push(guest.peer, host.link, [script])) == {"saved"}
            assert why(host) == ["content"] and list(dropped(host)) == ["off"]
            assert not (host.drop / "off").stat().st_mode & 0o111

    run(go())


def test_pairing_alone_gives_no_grant(tmp_path):
    async def go():
        async with granted(tmp_path, routes="anywhere") as (host, guest):
            other = await Device("other", tmp_path / "other").start()
            host.peer.trust.pin(other.peer.id, [], "other")
            await push(other.peer, host.link, [source(tmp_path)])
            assert why(host) == [None] and not dropped(host)
            assert host.grants._grant(other.peer.id) is None
            await other.stop()

    run(go())


@pytest.mark.parametrize("comes", [True, False])
def test_it_waits_a_little_for_a_local_path(tmp_path, monkeypatch, comes):
    async def go():
        monkeypatch.setattr(peer_module, "LOCAL_PATH", 20 if comes else 0.3)
        async with granted(tmp_path) as (host, guest):
            with monkeypatch.context() as away:
                not_local(away)
                sending = asyncio.create_task(push(guest.peer, host.link, [source(tmp_path)]))
                if comes:
                    await asyncio.sleep(1)
                    assert not host.asked and not dropped(host)
                else:
                    await asyncio.wait_for(asyncio.wait({sending}), 20)
            assert statuses(await asyncio.wait_for(sending, 20)) == {"saved"}
            assert why(host) == ([] if comes else ["not_local"])
            assert len(dropped(host)) == comes

    run(go())


@pytest.mark.parametrize("routes", ["local", "anywhere"])
def test_pairing_again_gives_no_grant_back(tmp_path, routes):
    async def go():
        async with granted(tmp_path, routes=routes) as (host, guest):
            record = host.peer.trust.paired(guest.peer.id)
            host.peer.receive_grants = False  # unpairing revokes it also while the experiment is off
            assert host.peer.trust.unpair(guest.peer.id)
            host.peer.receive_grants = True
            host.peer.trust._write(guest.peer.id, record)  # a contact that an app brings back
            await push(guest.peer, host.link, [source(tmp_path)])
            host.grants.make(guest.peer.id, host.drop, "never", routes=routes)
            host.peer.trust.pin(guest.peer.id, [], "guest")
            await push(guest.peer, host.link, [source(tmp_path)])
            assert why(host) == ["revoked", "pairing_ended"] and not dropped(host)

    run(go())


def asks(grants, peer, delivery="d1", local=True, **change):
    items = [{"id": "1", "kind": "file", "path": "a", "size": 1}]
    given: dict = {"needed": 1, "whole": True, "every": True, "by": "nobody"} | change
    return grants.take(
        peer, trust.Asked(delivery, items, local=local, free=lambda _: 100, writing=lambda _: 0, **given)
    )


@pytest.fixture
def store(tmp_path):
    """A store with one grant, and its peer."""
    kept, peer = trust.Trust(tmp_path / "state"), "ab" * 32
    kept.pin(peer, [], "phone")
    (tmp_path / "me" / "drop").mkdir()
    kept.grants.set(must_stay_free=0)
    kept.grants.make(peer, tmp_path / "me" / "drop", "never", daily_deliveries=2, at_once=1)
    return kept.grants, peer


TAKES = """
import sys
from pathlib import Path
from peerdrop_py.v2 import trust
trust._account_home = lambda: None
items = [{"id": "1", "kind": "file", "path": "a", "size": 1}]
asked = trust.Asked(sys.argv[3], items, 1, True, True, "nobody", True, lambda _: 100, lambda _: 0)
said = trust.Trust(Path(sys.argv[1])).grants.take(sys.argv[2], asked)
if isinstance(said, trust.Running):
    said.sent = True
    said = "accept"
print(said, flush=True)
sys.stdin.read()
"""


@pytest.mark.parametrize(
    "record, change",
    [("uses", {"uses": {}}), ("uses", {"v": True}), ("settings", {"v": True}), ("grant", {"id": None})],
)
def test_unknown_record_values_ask(store, record, change):
    grants, peer = store
    name = record if record == "settings" else f"{record}-{peer}"
    grants._write(name, grants._read(name) | change)
    assert asks(grants, peer) == "unreadable"


def test_a_stored_local_grant_stays_local(store):
    """As a program from before "from anywhere" wrote it: nothing that receives makes it wider."""
    grants, peer = store
    name = f"grant-{peer}"
    before = grants._read(name)
    assert before["routes"] == "local"
    assert asks(grants, peer, local=False) == "not_local"
    asks(grants, peer).release()
    grants.pause()
    grants.pause(False)
    assert grants._read(name) == before and asks(grants, peer, "d2", local=False) == "not_local"
    # One that does not say where covers nothing, and a new one is local unless the person chose.
    grants._write(name, {key: value for key, value in before.items() if key != "routes"})
    assert asks(grants, peer) == asks(grants, peer, local=False) == "unreadable"
    for routes, said in ("anywhere", "anywhere"), (None, "local"):
        grants.make(peer, before["folder"]["path"], "never", **({"routes": routes} if routes else {}))
        assert grants._read(name)["routes"] == said


def test_pairings_in_the_same_millisecond_are_distinct(store, monkeypatch):
    grants, peer = store
    monkeypatch.setattr(trust.time, "time", lambda: 1000.0001)
    grants.trust.pin(peer, [], "phone")
    grants.make(peer, grants._read(f"grant-{peer}")["folder"]["path"], "never")
    monkeypatch.setattr(trust.time, "time", lambda: 1000.0002)
    grants.trust.pin(peer, [], "phone")
    assert asks(grants, peer) == "pairing_ended"


def test_two_processes_on_one_store_and_a_crash(store):
    grants, peer = store

    def other(delivery):
        args = [sys.executable, "-c", TAKES, str(grants.folder.parent), peer, delivery]
        here = Path(__file__).parents[1]
        return subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, cwd=here)

    with other("x1") as first:
        assert first.stdout and first.stdout.readline() == "accept\n"
        assert asks(grants, peer) == asks(grants, peer, "x1") == "at_once"
        grants.make(peer, grants._read(f"grant-{peer}")["folder"]["path"], "never", daily_deliveries=2)
        assert asks(grants, peer, needed=100) == "free_space"  # the other process holds one byte
        fits = asks(grants, peer, needed=99)
        assert isinstance(fits, trust.Running)
        fits.release()
        first.kill()  # the system frees its lock, and its use stays
    running = asks(grants, peer)
    assert isinstance(running, trust.Running)
    with other("x2") as second:
        assert second.communicate("")[0] == "daily_deliveries\n"
    running.sent = True
    running.release()
    assert asks(grants, peer, "d2") == "daily_deliveries"
    assert not list(grants.folder.glob("run-*"))


def test_other_stores_in_this_process_hold_their_room(store):
    grants, peer = store
    grants.make(peer, grants._read(f"grant-{peer}")["folder"]["path"], "never")
    running = asks(trust.Grants(grants.folder.parent, grants.trust), peer, "x1", needed=60)
    assert isinstance(running, trust.Running)
    assert asks(grants, peer, needed=41) == "free_space"
    fits = asks(grants, peer, needed=40)
    assert isinstance(fits, trust.Running)
    fits.release()
    running.release()


def test_all_that_this_process_writes_holds_its_room(tmp_path):
    """Also what another peer object in it receives, and what a person accepted there."""

    async def go():
        async with granted(tmp_path) as (host, guest):
            file = source(tmp_path)
            drive = host.drop.stat().st_dev
            guest.peer._room_held["x"] = drive, {"1": 96}
            host.peer.free = lambda _: 100
            await push(guest.peer, host.link, [file])
            guest.peer._room_held["x"] = drive, {"1": 95}
            await push(guest.peer, host.link, [file])
            guest.peer._room_held.clear()
            assert why(host) == ["free_space"] and dropped(host) == {"a.txt": b"hello"}

    run(go())


def test_a_free_retry_needs_room_for_every_item(tmp_path, monkeypatch):
    async def go():
        reached, more = sticks(monkeypatch)
        async with granted(tmp_path) as (host, guest):
            files = [source(tmp_path), source(tmp_path, "big.bin", b"b" * 200_000)]
            sending = asyncio.create_task(push(guest.peer, host.link, files, delivery="d1"))
            await asyncio.wait_for(reached.wait(), 20)
            await until(lambda: (host.drop / "a.txt").exists())
            host.grants.pause()
            await asyncio.wait_for(sending, 20)
            more.set()
            host.grants.pause(False)
            host.peer.free, host.to_offers = lambda _: 200_004, "no"
            await push(guest.peer, host.link, files, delivery="d1")
            host.peer.free = lambda _: 200_005
            assert statuses(await push(guest.peer, host.link, files, delivery="d1")) == {"saved"}
            assert why(host) == ["free_space"] and len(uses(host, guest)) == 1

    run(go())


@pytest.mark.parametrize("how", ["missing", "failed"])
def test_lost_settings_come_back_only_by_pausing_or_turning_on(store, how):
    grants, peer = store
    file = grants.folder / "settings.json"
    path = grants._read(f"grant-{peer}")["folder"]["path"]

    def lose():
        file.unlink() if how == "missing" else file.write_text("{", "utf-8")

    lose()
    before = {f.name: f.read_bytes() for f in grants.folder.iterdir()}
    assert asks(grants, peer) == "unreadable"
    for act in (
        lambda: grants.make(peer, path, "never"),
        lambda: grants.set(must_stay_free=1),
        lambda: grants.pause(False),
    ):
        with pytest.raises(trust.SettingsLost):
            act()
    assert {f.name: f.read_bytes() for f in grants.folder.iterdir()} == before
    grants.pause()
    assert grants._settings() == trust.SETTINGS | {"paused": True}
    lose()
    grants.pause(False, lost=True)
    assert grants._settings() == trust.SETTINGS
    lose()
    grants.revoke(peer)
    assert grants._read(f"grant-{peer}")["revoked"]


@pytest.mark.skipif(os.name != "posix", reason="needs directory read permissions")
def test_unreadable_directory_is_not_empty(store):
    grants, peer = store
    settings = grants.folder / "settings.json"
    mode = grants.folder.stat().st_mode
    running = asks(grants, peer)
    assert isinstance(running, trust.Running)
    grants.folder.chmod(0o300)  # known names work, listing does not
    try:
        if os.access(grants.folder, os.R_OK):
            pytest.skip("this account can still list the folder")
        assert grants.again(running, True) == "unreadable"
        settings.unlink()
        with pytest.raises(trust.SettingsLost):
            grants.set(must_stay_free=1)
        assert not settings.exists()
    finally:
        grants.folder.chmod(mode)
        running.release()


def test_invalid_pause_flags_leave_settings_alone(store):
    grants, _ = store
    before = grants._settings()
    with pytest.raises(ValueError):
        grants.pause(1)
    assert grants._settings() == before
    (grants.folder / "settings.json").unlink()
    with pytest.raises(ValueError):
        grants.pause(False, lost="no")
    assert not (grants.folder / "settings.json").exists()


def test_clock_moves_back_during_the_count(store, monkeypatch):
    grants, peer = store
    now = trust._now()
    monkeypatch.setattr(trust, "_now", lambda: now)
    first = asks(grants, peer)
    assert isinstance(first, trust.Running)
    first.sent = True
    first.release()
    times = iter([now])
    monkeypatch.setattr(trust, "_now", lambda: next(times, now - 1))
    second = asks(grants, peer, "d2")
    assert isinstance(second, trust.Running)
    try:
        assert grants._uses(peer)["last_use_ms"] == now
        assert grants.again(second, True) == "clock"
    finally:
        second.release()


def test_an_end_that_passed_is_noted_beside_another_word(store, monkeypatch):
    grants, peer = store
    grants.make(peer, grants._read(f"grant-{peer}")["folder"]["path"], trust._now() + trust.DAY)
    later = trust._now() + 2 * trust.DAY
    grants.pause()
    real = trust._now
    monkeypatch.setattr(trust, "_now", lambda: later)
    settings = (grants.folder / "settings.json").read_bytes()
    (grants.folder / "settings.json").unlink()
    assert asks(grants, peer) == "unreadable" and not grants._read(f"grant-{peer}")["ended"]
    (grants.folder / "settings.json").write_bytes(settings)
    assert asks(grants, peer) == "paused"
    monkeypatch.setattr(trust, "_now", real)
    grants.pause(False)
    assert asks(grants, peer) == "ended"


def test_both_homes_are_refused(tmp_path, monkeypatch, store):
    grants, peer = store
    login = tmp_path / "login"
    (login / ".config").mkdir(parents=True)
    (login / "inbox").mkdir()
    monkeypatch.setattr(trust, "_account_home", lambda: str(login))
    for folder in login, login / ".config", tmp_path / "me", tmp_path:
        with pytest.raises(ValueError):
            grants.make(peer, folder, "never")
    grants.make(peer, login / "inbox", "never")
    for name in "HOME", "USERPROFILE":
        monkeypatch.setenv(name, str(tmp_path / "gone"))
    grants.make(peer, tmp_path / "me", "never")  # no home any more
    monkeypatch.setattr(trust, "_account_home", lambda: None)
    with pytest.raises(ValueError):
        grants.make(peer, tmp_path / "me", "never")
    assert asks(grants, peer) == "folder"


def test_a_use_that_counted_some_items_makes_no_retry_free(store):
    grants, peer = store
    for every, left in (False, 1), (True, 0):
        running = asks(grants, peer, by="grant", every=every)
        assert isinstance(running, trust.Running)
        running.sent = True
        running.release()
        assert len(grants._uses(peer)["uses"]) == 2 - left
    again = asks(grants, peer, by="grant")
    assert isinstance(again, trust.Running) and not again.use  # now all of it was counted
    again.release()


def test_a_new_grant_keeps_the_uses_and_heals_a_wrong_clock(store, monkeypatch):
    grants, peer = store
    real = trust._now
    monkeypatch.setattr(trust, "_now", lambda: real() + 10 * trust.DAY)
    running = asks(grants, peer)
    assert isinstance(running, trust.Running)
    running.sent = True
    running.release()
    monkeypatch.setattr(trust, "_now", real)
    assert asks(grants, peer, "d2") == "clock"
    folder = grants._read(f"grant-{peer}")["folder"]["path"]
    grants.make(peer, folder, "never", daily_deliveries=1)
    assert asks(grants, peer, "d2") == "daily_deliveries"


def test_who_and_what_may_get_a_grant(tmp_path, store):
    grants, peer = store
    drop = tmp_path / "me" / "drop"
    for args in [
        ("cd" * 32, drop, "never"), (peer, drop, 1), (peer, drop, True), (peer, drop, "soon"),
        (peer, tmp_path / "me", "never"), (peer, tmp_path / "state", "never"),
    ]:  # fmt: skip
        with pytest.raises(ValueError):
            grants.make(*args)
    for limits in {"files": 0}, {"weekdays": 1}, {"files": True}, {"routes": "other"}:
        with pytest.raises(ValueError):
            grants.make(peer, drop, "never", **limits)
    with pytest.raises(OSError):
        grants.make(peer, drop / "new", "never")
    assert not (drop / "new").exists()


def test_it_saves_through_the_folder_that_it_opened(tmp_path):
    """On Windows nobody can move it meanwhile. Elsewhere the files follow the opened folder."""
    path, moved = tmp_path / "me" / "drop", tmp_path / "me" / "moved"
    path.mkdir()
    folder = trust.Folder(path)
    try:
        if os.name == "nt":
            with pytest.raises(OSError):
                path.rename(moved)
            return
        path.rename(moved)
        path.mkdir()
        (folder.root / "a.txt").write_text("hello")
        assert [f.name for f in moved.iterdir()] == ["a.txt"] and not list(path.iterdir())
    finally:
        folder.close()


@pytest.mark.parametrize("on", [True, False])
@pytest.mark.parametrize("end", ["revoke", "unpair"])
def test_a_kept_lock_asks_the_person(tmp_path, monkeypatch, on, end):
    """Another program keeps the lock of the store (G5). What the person ends meanwhile waits for it, and
    counts from then on."""

    async def go():
        async with granted(tmp_path) as (host, guest):
            host.peer.receive_grants = on
            held = code.claim(host.grants.lock.file)
            assert held is not None
            try:
                with monkeypatch.context() as short:
                    short.setattr(code, "PATIENCE", 0.2)
                    assert statuses(await push(guest.peer, host.link, [source(tmp_path)])) == {"saved"}
                    assert why(host) == ["unreadable" if on else None] and len(host.files()) == 1
                act = host.grants.revoke if end == "revoke" else host.peer.trust.unpair
                ending = asyncio.create_task(asyncio.to_thread(act, guest.peer.id))
                await asyncio.sleep(0.2)
                assert not ending.done()
            finally:
                code.release(held)
            await ending
            out = await push(guest.peer, host.link, [source(tmp_path, "b.txt")])
            if end == "revoke":
                assert statuses(out) == {"saved"} and why(host)[1:] == ["revoked" if on else None]
            else:
                assert out["declined"] == "unauthorized" and len(host.asked) == 1
            assert not dropped(host)

    run(go())


@pytest.mark.parametrize(
    "damage", ["{", "{}", "null", "[]", {"trust": "friend"}, {"peer": "ab" * 32}, {"paired": None}, {"revoked": 1}]
)
def test_a_pairing_that_cannot_be_read_lets_nobody_in(tmp_path, damage):
    async def go():
        async with granted(tmp_path) as (host, guest):
            guest.peer.attempts = 1
            trusted, peer = host.peer.trust, guest.peer.id
            if isinstance(damage, dict):
                trusted._write(peer, trusted.paired(peer) | damage)
            else:
                (trusted.folder / f"{peer}.json").write_text(damage, "utf-8")
            for look in trusted.paired, trusted.revoked:
                with pytest.raises(ValueError):
                    look(peer)
            out = await push(guest.peer, host.link, [source(tmp_path)])
            assert statuses(out) == {"not_delivered"}
            assert not host.asked and not dropped(host) and not host.files()

    run(go())


def test_no_peer_folder_needs_no_windows_lock(tmp_path, monkeypatch):
    monkeypatch.setattr(code, "OPEN_FILES_STAY", True)
    trusted = trust.Trust(tmp_path / "state")
    assert trusted.paired("ab" * 32) is None
    assert not trusted.lock.file.exists()


def test_a_file_that_is_open_elsewhere_is_tried_again(store, monkeypatch):
    """Windows replaces no file while somebody reads it, and lets nobody read one that is replaced."""
    grants, peer = store
    trusted, left = grants.trust, [3]

    def busy(do):
        def first(*args, **kwargs):
            if left[0]:
                left[0] -= 1
                raise PermissionError("another program has it open")
            return do(*args, **kwargs)

        return first

    monkeypatch.setattr(code, "OPEN_FILES_STAY", True)
    monkeypatch.setattr(code, "PATIENCE", 0.1)
    monkeypatch.setattr(code, "BRIEF", 0.3)
    with monkeypatch.context() as reading:
        reading.setattr(Path, "read_text", busy(Path.read_text))
        held = code.claim(trusted.lock.file)
        assert held is not None
        try:
            assert trusted.paired(peer)["label"] == "phone"
            left[0] = 10**9  # an error, and not "no record"
            for look in trusted.paired, trusted.revoked:
                with pytest.raises(PermissionError):
                    look(peer)
        finally:
            code.release(held)
    left[0] = 3
    with monkeypatch.context() as writing:
        writing.setattr(os, "replace", busy(os.replace))
        assert trusted.unpair(peer)
    assert trusted.revoked(peer)
