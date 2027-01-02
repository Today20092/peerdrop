"""Upload §11.11 with generated files and a controllable clock."""

import asyncio
import json
import os
import threading
from time import perf_counter, sleep
from io import BytesIO, FileIO

import pytest
from blake3 import blake3
from test_v2_seal import DAY, H, S, SENDER, VERSION, setup

from peerdrop_py.rules import Declined, ItemFailed, Malformed
from peerdrop_py.v2 import frames, holding, messages, offer, room, upload
from peerdrop_py.v2.data import Header


class Stream:
    def __init__(self, data):
        self.read_from = BytesIO(data)

    async def read(self, n):
        return self.read_from.read(n)


def test_slow_steady_upload_outlives_idle_limit(tmp_path, monkeypatch):
    from types import SimpleNamespace

    clock = SimpleNamespace(seconds=0)
    clock.monotonic = lambda: clock.seconds
    monkeypatch.setattr(room, "time", clock)
    monkeypatch.setattr(upload, "time", clock)
    holder = room.Room(tmp_path / "h")
    holder.open(room.Totals(2**30, 4, 2**20))
    now = holding.now_ms()

    class Steady(Stream):
        async def read(self, n):
            clock.seconds += 0.5
            if clock.seconds % 30 == 0:
                assert holder.taken(now)[0] == 1
            return await super().read(min(n, 16))

    async def run():
        with (tmp_path / "source").open("w+b") as f:
            f.write(b"x" * 30_000)
            f.flush()
            _, _, id, ask, _ = setup(tmp_path / "s", f)
        raw = b"s" * ask["sealed_bytes"]
        item = {"id": "0", "kind": "file", "path": "0", "size": len(raw)}
        marked = {"delivery_id": ask["upload_id"], "x-peerdrop-hold": id, "items": [item]}

        async def yes(_):
            return room.Answer("yes")

        def free():
            return 2**40

        reply, _ = await holder.answer(ask, H, S, "127.0.0.1", yes, free, lambda: now)
        assert reply and reply["state"] == "reserved"
        with upload.stage(holder, H, S, ask, marked, free, lambda: now) as writer:
            stream = Steady(raw + blake3(raw).digest())
            await writer.receive(Header("t", "0", 0, len(raw)), stream, item, None)
        assert clock.seconds * 1000 > room.LASTS
        assert holder.received(S, id) == len(raw)

    asyncio.run(run())


def test_unpairing_ends_an_upload_at_once(tmp_path):
    from peerdrop_py.v2.trust import Trust

    trust = Trust(tmp_path / "h")
    trust.pin(S, [], "a phone")
    holder = trust.room
    holder.open(room.Totals(2**30, 4))
    now = holding.now_ms()

    class Unpairs(Stream):
        async def read(self, n):
            if self.read_from.tell() == 16:
                assert trust.unpair(S)
            return await super().read(min(n, 16))

    async def run():
        with (tmp_path / "source").open("w+b") as f:
            f.write(b"x" * 1000)
            f.flush()
            _, _, id, ask, _ = setup(tmp_path / "s", f)
        size = ask["sealed_bytes"]
        item = {"id": "0", "kind": "file", "path": "0", "size": size}
        marked = {"delivery_id": ask["upload_id"], "x-peerdrop-hold": id, "items": [item]}

        async def yes(_):
            return room.Answer("yes")

        def free():
            return 2**40

        reply, _ = await holder.answer(ask, H, S, "127.0.0.1", yes, free, lambda: now)
        assert reply and reply["state"] == "reserved"
        with upload.stage(holder, H, S, ask, marked, free, lambda: now) as writer:
            with pytest.raises(ItemFailed, match="not_saved"):
                await writer.receive(Header("t", "0", 0, size), Unpairs(b"s" * size), item, None)
            assert writer.offset == 16
        assert holder.taken(now) == (0, 0)
        assert not writer.path.exists()

    asyncio.run(run())


@pytest.mark.parametrize("at", ["a broken stream", "the end"])
def test_a_stop_during_the_last_save_loses_nothing(tmp_path, monkeypatch, at):
    """The stream of a sender that pauses may end before its `pause` is here, which then finds the disk busy."""
    holder = room.Room(tmp_path / "h")
    holder.open(room.Totals(2**30, 4, 2**20))
    now = holding.now_ms()

    async def run():
        with (tmp_path / "source").open("w+b") as f:
            f.write(b"x" * 1000)
            f.flush()
            _, _, id, ask, _ = setup(tmp_path / "s", f)
        size = ask["sealed_bytes"]
        raw = b"s" * size
        sent = 16 if at == "a broken stream" else size
        item = {"id": "0", "kind": "file", "path": "0", "size": size}
        marked = {"delivery_id": ask["upload_id"], "x-peerdrop-hold": id, "items": [item]}

        async def yes(_):
            return room.Answer("yes")

        def free():
            return 2**40

        class Breaks(Stream):
            async def read(self, n):
                if self.read_from.tell() == sent < size:
                    raise OSError("reset")
                return await super().read(min(n, 16))

        reply, _ = await holder.answer(ask, H, S, "127.0.0.1", yes, free, lambda: now)
        assert reply and reply["state"] == "reserved"
        with upload.stage(holder, H, S, ask, marked, free, lambda: now) as writer:
            stream = Breaks(raw + blake3(raw).digest())
            taking = asyncio.create_task(writer.receive(Header("t", "0", 0, size), stream, item, None))
            loop, fsync = asyncio.get_running_loop(), os.fsync

            def stops(fd):
                if fd == writer.file.fileno() and not taking.cancelling():
                    loop.call_soon_threadsafe(taking.cancel)
                    sleep(0.05)
                fsync(fd)

            monkeypatch.setattr(os, "fsync", stops)
            await asyncio.wait({taking})
        [placed] = holder._load()[1]
        assert (placed["offset"], placed["received"]) == (sent, sent)

    asyncio.run(run())


@pytest.mark.parametrize("paused", [False, True])
def test_a_save_that_the_disk_refused_is_not_tried_again(tmp_path, monkeypatch, paused):
    """The disk may say yes the second time, and the bytes are gone all the same."""
    holder = room.Room(tmp_path / "h")
    holder.open(room.Totals(2**30, 4, 2**20))
    now = holding.now_ms()

    async def run():
        with (tmp_path / "source").open("w+b") as f:
            f.write(b"x" * 1000)
            f.flush()
            _, _, id, ask, _ = setup(tmp_path / "s", f)
        size = ask["sealed_bytes"]
        raw = b"s" * size
        item = {"id": "0", "kind": "file", "path": "0", "size": size}
        marked = {"delivery_id": ask["upload_id"], "x-peerdrop-hold": id, "items": [item]}

        async def yes(_):
            return room.Answer("yes")

        def free():
            return 2**40

        reply, _ = await holder.answer(ask, H, S, "127.0.0.1", yes, free, lambda: now)
        assert reply and reply["state"] == "reserved"
        with upload.stage(holder, H, S, ask, marked, free, lambda: now) as writer:
            loop, fsync, refused = asyncio.get_running_loop(), os.fsync, []

            def refuses(fd):
                if fd == writer.file.fileno() and not refused:
                    refused.append(True)
                    if paused:
                        loop.call_soon_threadsafe(taking.cancel)
                        sleep(0.05)
                    raise OSError("bad disk")
                fsync(fd)

            monkeypatch.setattr(os, "fsync", refuses)
            stream = Stream(raw + blake3(raw).digest())
            taking = asyncio.create_task(writer.receive(Header("t", "0", 0, size), stream, item, None))
            with pytest.raises((OSError, asyncio.CancelledError)):  # which one depends on when the pause lands
                await taking
        [placed] = holder._load()[1]
        assert refused and placed["offset"] == 0 and "digest" not in placed
        with upload.stage(holder, H, S, ask, marked, free, lambda: now) as writer:
            assert writer.path.stat().st_size == 0  # so what was refused is written again, not read back

    asyncio.run(run())


def test_upload_and_commit(tmp_path, monkeypatch):
    async def run():
        with (tmp_path / "source").open("w+b") as f:
            f.write(b"generated" * 4096)
            f.flush()
            s, _, id, ask, reply = setup(tmp_path / "sender", f)
            out = BytesIO()
            evidence = s.seal_file(id, SENDER, VERSION, f, out)
        raw = out.getvalue()
        digest = blake3(raw)
        now = holding.now_ms()
        older = now - 2 * 365 * DAY
        msg = {"sender": S, "hold_id": id}
        commit = {
            **msg,
            "op": "commit",
            "upload_id": ask["upload_id"],
            "standby": False,
            "sealed_blake3": digest.hexdigest(),
            **evidence,
        }
        item = {"id": "0", "kind": "file", "path": "0", "size": len(raw)}

        def checked(raw):
            return offer.offer(frames.parse(json.dumps(raw).encode()))

        marked = checked(
            {
                "type": "offer",
                "transfer_id": "t",
                "delivery_id": ask["upload_id"],
                "x-peerdrop-hold": id,
                "items": [item],
            }
        )
        assert "x-peerdrop-hold" in messages.needs(marked)
        with pytest.raises(Malformed):
            checked(marked | {"items": [item | {"mime": "text/plain"}]})

        def restart():
            return room.Room(tmp_path / "holder")

        def free():
            return 2**40

        async def yes(_):
            return room.Answer("yes", reply["expires_at_ms"])

        async def answer(request, at=now):
            said, _ = await restart().answer(request, H, S, "127.0.0.1", yes, free, lambda: at)
            assert said
            return said["state"]

        def stage(at=now, request=ask):
            return upload.stage(restart(), H, S, request, marked, free, lambda: at)

        def header(offset=0):
            return Header("t", "0", offset, len(raw) - offset)

        restart().open(room.Totals(2**30, 4, 2**20))
        status = msg | {"op": "status"}
        stop = msg | {"op": "stop"}
        assert await answer(commit) == "unknown"
        assert await answer(ask) == "reserved"
        with pytest.raises(Declined), stage(request=None):
            pass
        # The stop overtakes the first commit of a whole upload.
        with stage() as writer:
            await writer.receive(header(), Stream(raw + digest.digest()), item, None)
        assert await answer(stop) == "stopped"
        assert await answer(commit) == "unknown"
        assert not writer.path.exists() and restart().taken(now) == (0, 0)
        assert await answer(ask) == "reserved"
        half = len(raw) // 2
        for attempt in range(6):
            with stage() as writer, pytest.raises(ItemFailed):
                await writer.receive(header(), Stream(raw[:half]), item, None)
            if attempt < 5:
                assert restart().received(S, id) == (attempt + 1) * half
        assert await answer(status) == "unknown"
        assert await answer(ask) == "reserved"
        with stage() as writer, pytest.raises(ItemFailed):
            await writer.receive(header(), Stream(raw[:half]), item, None)
        assert await answer(status, now - 1) == "partial"
        assert await answer(status, older) == "partial"
        with pytest.raises(Declined, match="busy"), stage(older):
            pass
        with stage(now - 1) as writer:
            assert writer.offset == half
            prefix = blake3(writer.path.read_bytes())
            await writer.receive(header(half), Stream(raw[half:] + digest.digest()), item, prefix)
            path = writer.path
        assert await answer(commit, older) == "partial"
        assert await answer(commit) == "held"
        for at in (now - 1, older, now + room.LASTS):
            assert await answer(status, at) == "held"
            assert await answer(commit, at) == "held"
            assert path.read_bytes() == raw
        assert await answer(commit | {"envelope": "wrong"}) == "denied"
        assert restart().held() == 1
        assert restart().received(S, id) == len(raw)
        with monkeypatch.context() as patch:

            def blocked(*args, **kwargs):
                raise PermissionError

            patch.setattr(type(path), "unlink", blocked)
            assert await answer(stop) == "pending"
            assert restart().taken(now) == (1, len(raw))
        assert await answer(stop) == "stopped"
        assert await answer(commit) == "stopped"  # the stop overtook a repeat
        assert not path.exists() and restart().taken(now) == (0, 0)
        assert await answer(stop) == "stopped"
        assert await answer(commit, reply["expires_at_ms"]) == "unknown"

    asyncio.run(run())


@pytest.mark.parametrize("stop", ["revoke", "cancel", "denied", "lost", "overtook"])
def test_restart_after_commit(tmp_path, stop):
    from peerdrop_py.v2 import hold

    with (tmp_path / "source").open("w+b") as f:
        f.write(b"abc" * 1024)
        f.flush()
        s, r, id, ask, reply = setup(tmp_path, f)

        def reader():
            return upload.SealedReader(lambda: s.segments(id, SENDER, VERSION, f))

        interrupted = reader()
        first = interrupted.read(111)
        interrupted.close()
        resumed = reader()
        assert resumed.read(111) == first
        sealed = first + resumed.read(8192)
        assert resumed.read(1) == b""
        assert s.commit(id) is None  # nothing was uploaded yet
        s.uploaded(id)
        commit = s.commit(id)
        assert commit and commit["sealed_blake3"] == blake3(sealed).hexdigest()
    now = holding.now_ms()
    behind = now - 2 * 365 * DAY
    reopened = room.Placements(tmp_path)
    status = reopened.due(id, behind)
    assert status and status["op"] == "status"
    assert reopened.commit(id, behind) == commit
    if stop == "lost":
        assert reopened.heard(status, reply | {"op": "status"})
        assert reopened.all()[id]["state"] == "unconfirmed"
        assert (reopened.due(id) or {})["op"] == "status"
        return
    if stop == "overtook":
        s.stop(id)
        assert s.commit(id) is None
        held = reply | {"op": "commit", "state": "held", "upload_id": ask["upload_id"]}
        held["sealed_blake3"] = commit["sealed_blake3"]
        assert s.heard(commit, held) and s.all()[id]["state"] == "stopping"
        asked = s.due(id)
        assert s.heard(asked, asked | {"state": "stopped"}) and not s.heard(commit, held)
        assert s.all()[id]["state"] == "gone"
        return
    if stop == "denied":
        assert reopened.heard(commit, reply | {"op": "commit", "state": "denied"})
    else:
        said = reply | {
            "op": "status",
            "state": "held",
            "upload_id": ask["upload_id"],
            "sealed_blake3": commit["sealed_blake3"],
        }
        assert not reopened.heard(status, said | {"sealed_blake3": "00" * 32})
        assert reopened.heard(status, said)
        other = s.place(S, H, ask["recipient"], 16, now + 60 * DAY)
        assert other
        s.stop(other, now + 40 * DAY)
        assert s.all(now + 40 * DAY)[id]["state"] == "unconfirmed"
        again = room.Placements(tmp_path)
        assert again.all()[id]["state"] == "held"
        assert again.due(id, behind) == status
        if stop == "revoke":
            permission = hold.read_permission(ask["permission"], ask["recipient"])
            r.answer({"op": "revoke", "permission_id": permission.permission_id}, S, ask["recipient"], True, behind)
        else:
            again.stop(id, behind)
    assert (room.Placements(tmp_path).due(id, behind) or {})["op"] == "stop"


def test_a_stop_while_the_worker_saves_its_proof_is_kept(tmp_path, monkeypatch):
    with (tmp_path / "source").open("w+b") as f:
        f.write(b"abc")
        f.flush()
        s, _, id, _, _ = setup(tmp_path, f)
        store, stopping = room.Placements._store, threading.Thread(target=s.stop, args=(id,))

        def slow(self, sent):
            if "evidence" in sent[id] and threading.current_thread() is not stopping:
                stopping.start()
                stopping.join(0.3)  # it waits for this step, or writes in the middle of it
            store(self, sent)

        monkeypatch.setattr(room.Placements, "_store", slow)
        reader = upload.SealedReader(lambda: s.segments(id, SENDER, VERSION, f))
        while reader.read(8192):
            pass
        stopping.join()
    assert s.all()[id]["state"] == "stopping"


def test_closing_a_sealed_reader_waits_for_a_read(tmp_path):
    with (tmp_path / "source").open("w+b") as f:
        f.write(b"abc")
        f.flush()
        s, _, id, _, _ = setup(tmp_path, f)
        reading, go_on = threading.Event(), threading.Event()

        class Slow:
            def __getattr__(self, name):
                return getattr(f, name)

            def read(self, n):
                reading.set()
                go_on.wait(5)
                return f.read(n)

        reader = upload.SealedReader(lambda: s.segments(id, SENDER, VERSION, Slow()))
        worker = threading.Thread(target=reader.read, args=(8192,))
        worker.start()
        assert reading.wait(5)
        threading.Timer(0.2, go_on.set).start()
        try:
            reader.close()
        finally:
            go_on.set()
            worker.join()
    assert s.all()[id]["state"] == "reserved"


def connected_room(home, sender, holder, known=True):
    from test_v2_holding import R, SEED, pair
    from test_v2_hold_room import yes

    if known:
        pair(holder, sender)
    holder.room.open(room.Totals(3 << 30, 10, None if known else 1 << 30))
    holder.hold = yes
    holder.hold_free = lambda: 4 << 30
    recipient = holding.Holding(home / "r")
    recipient.choose(R, sender.id, holding.Choice((holder.id,), False, 2 << 30))
    allow = recipient.due(SEED, R, sender.id, False)[0]
    assert sender.holds.answer(allow, sender.id, R, True)["state"] == "stored"


def test_a_full_holder_says_so_before_the_source_is_read(tmp_path):
    """By its limits when it is asked for room, and by its disk when the upload starts."""
    from test_v2_holding import R, device, meet, run

    class Source:
        def __init__(self, file):
            self.file, self.reads = file, 0

        def __getattr__(self, name):
            return getattr(self.file, name)

        def read(self, n):
            self.reads += 1
            return self.file.read(n)

    async def go():
        async with device(tmp_path / "s") as s, device(tmp_path / "h") as h:
            sender, holder = s[0], h[0]
            connected_room(tmp_path, sender, holder)
            with (tmp_path / "source").open("w+b") as file:
                file.write(b"x" * 1000)
                file.flush()
                source, ends = Source(file), holding.now_ms() + DAY
                id = sender.placements.place_file(sender.id, holder.id, R, VERSION, source, ends)
                ours, _ = await meet(s, h)
                holder.room.open(room.Totals(1000, 10))
                assert await ours.upload_hold(id, VERSION, source) == "full"
                holder.room.open(room.Totals(4 << 30, 10))
                assert await ours.settle_hold(id) == "reserved"
                free, holder.hold_free = holder.hold_free, lambda: 0
                assert await ours.upload_hold(id, VERSION, source) is None
                assert not source.reads and sender.placements.all()[id]["state"] == "reserved"
                holder.hold_free = free
                assert await ours.upload_hold(id, VERSION, source) == "held" and source.reads
                await ours.end()

    run(go())


def test_resume_after_disconnect_and_missing_commit_response(tmp_path, monkeypatch):
    from test_v2_holding import R, device, meet, run
    from test_v2_hold_room import yes
    from peerdrop_py.v2 import persistent, seal

    async def transfer(source):
        async with device(tmp_path / "s") as s:
            sender = s[0]
            async with device(tmp_path / "h") as h:
                holder = h[0]
                connected_room(tmp_path, sender, holder)
                id = sender.placements.place_file(sender.id, holder.id, R, VERSION, source, holding.now_ms() + DAY)
                ours, theirs = await meet(s, h)
                checkpoint = upload.Upload.checkpoint

                async def interrupt(stage, more=False, digest=None):
                    if more and stage.offset < upload.WINDOW:
                        return  # a slow computer also makes one each second, and its new credit moves the cut
                    if more and stage.offset == upload.WINDOW:
                        await checkpoint(stage)
                        theirs.conn.close(frames.DONE, b"")
                        raise ItemFailed("not_received")
                    await checkpoint(stage, more, digest)

                with monkeypatch.context() as patch:
                    patch.setattr(upload.Upload, "checkpoint", interrupt)
                    assert await ours.upload_hold(id, VERSION, source) is None
                await ours.end()
                assert holder.room.received(sender.id, id) == upload.WINDOW
                assert holder.room.held() == 0

            async with device(tmp_path / "h") as h:
                holder = h[0]
                holder.hold = yes
                holder.hold_free = lambda: 4 << 30
                ours, _ = await meet(s, h)
                say = persistent.Control.say
                lost = []

                async def drop_held(stream, message):
                    if message.get("op") == "commit" and message.get("state") == "held":
                        lost.append(True)
                        return
                    await say(stream, message)

                with monkeypatch.context() as patch:
                    patch.setattr(persistent.Control, "say", drop_held)
                    assert await ours.upload_hold(id, VERSION, source) is None
                assert lost == [True] and holder.room.held() == 1
                assert holder.room.received(sender.id, id) == seal.sealed_bytes(2 * upload.WINDOW)
                assert sender.placements.due(id)["op"] == "status"
                assert await ours.settle_hold(id) == "held"
                await ours.end()

    with (tmp_path / "source").open("w+b") as source:
        source.write(b"a" * (2 * upload.WINDOW))
        source.flush()
        run(transfer(source))


@pytest.mark.parametrize("why", ["route_policy", "too_large"])
def test_an_upload_keeps_to_the_routes_and_caps_of_any_offer(tmp_path, monkeypatch, why):
    from test_v2_holding import R, device, meet, run
    from peerdrop_py.v2 import receive, route

    kinds, events = route._kinds, []

    async def transfer(source):
        async with device(tmp_path / "s") as s, device(tmp_path / "h") as h:
            sender, holder = s[0], h[0]
            sender.route_policy = "direct_only"
            holder.report = events.append
            connected_room(tmp_path, sender, holder, known=False)
            id = sender.placements.place_file(sender.id, holder.id, R, VERSION, source, holding.now_ms() + DAY)
            ours, _ = await meet(s, h)

            def relayed(conn):
                # Only the holder sees a relay, which may carry control but no file.
                return ["public_relay"] if conn.remote_id().to_bytes().hex() == sender.id else kinds(conn)

            with monkeypatch.context() as patch:
                if why == "route_policy":
                    patch.setattr(route, "_kinds", relayed)
                    patch.setattr(route, "CONTROL_PATH", 0.3)
                else:
                    patch.setattr(receive, "over_a_cap", lambda items, limits: True)
                assert await ours.upload_hold(id, VERSION, source) is None
            assert [e["reason"] for e in events if e["event"] == "declined"] == [why]
            assert holder._places._strangers
            [placed] = holder.room._load()[1]
            assert "file" not in placed and not list(holder.room.folder.glob("*.sealed"))
            assert await ours.settle_hold(id) == "reserved"
            assert await ours.upload_hold(id, VERSION, source) == "held"
            assert not holder._places._strangers
            await ours.end()

    with (tmp_path / "source").open("w+b") as source:
        source.write(b"a" * 4096)
        source.flush()
        run(transfer(source))


def test_a_packed_stream_that_was_not_agreed_ends_the_session(tmp_path, monkeypatch):
    from test_v2_holding import R, device, meet, run
    from peerdrop_py.v2 import send

    async def transfer(source):
        async with device(tmp_path / "s") as s, device(tmp_path / "h") as h:
            sender, holder = s[0], h[0]
            connected_room(tmp_path, sender, holder)
            id = sender.placements.place_file(sender.id, holder.id, R, VERSION, source, holding.now_ms() + DAY)
            ours, _ = await meet(s, h)
            monkeypatch.setattr(send, "Header", lambda *args, **kwargs: Header(*args, **kwargs | {"zstd": True}))
            assert await ours.upload_hold(id, VERSION, source) is None
            await asyncio.wait_for(ours.conn.closed(), 10)  # §7.1: not only this upload

    with (tmp_path / "source").open("w+b") as source:
        source.write(b"a" * 4096)
        source.flush()
        run(transfer(source))


@pytest.mark.skipif(os.environ.get("PEERDROP_HOLD_GIB") != "1", reason="opt in to the 1 GiB comparison")
def test_compare_ordinary_and_held_gib(tmp_path):
    from test_v2_holding import R, device, meet

    path = tmp_path / "generated"
    with path.open("wb") as f:
        for _ in range(1024):
            f.write(os.urandom(1 << 20))

    async def compare():
        async with device(tmp_path / "s") as s, device(tmp_path / "h") as h:
            sender, holder = s[0], h[0]
            connected_room(tmp_path, sender, holder)
            holder.inbox, holder.ask = tmp_path / "inbox", lambda offer: asyncio.sleep(0, True)
            ours, _ = await meet(s, h)
            start = perf_counter()
            sent = await ours.push([path])
            direct = perf_counter() - start
            assert [i["status"] for i in sent["items"]] == ["saved"]
            with path.open("rb") as source:
                start = perf_counter()
                id = sender.placements.place_file(sender.id, holder.id, R, VERSION, source, holding.now_ms() + DAY)
                assert await ours.upload_hold(id, VERSION, source) == "held"
                held = perf_counter() - start
            assert holder.room.held() == 1
            print(f"1 GiB ordinary {direct:.3f}s, held {held:.3f}s")
            await ours.end()

    asyncio.run(compare())


class Two:
    """One holder store that two processes have open. What a process knows beside the store is in its `Room`."""

    def __init__(self, home):
        self.a, self.b = (room.Room(home / "h") for _ in range(2))
        self.a.open(room.Totals(2**30, 4, 2**20))
        self.now = holding.now_ms()
        with (home / "source").open("w+b") as f:
            f.write(b"x" * 1000)
            f.flush()
            s, _, id, self.ask, reserved = setup(home / "s", f)
            out = BytesIO()
            evidence = s.seal_file(id, SENDER, VERSION, f, out)
        self.ends, self.raw, self.id = reserved["expires_at_ms"], out.getvalue(), id
        self.size, t = len(self.raw), blake3(self.raw).hexdigest()
        self.item = {"id": "0", "kind": "file", "path": "0", "size": self.size}
        self.offer = {"delivery_id": self.ask["upload_id"], "x-peerdrop-hold": id, "items": [self.item]}
        self.commit = self.about("commit") | {"upload_id": self.ask["upload_id"], "sealed_blake3": t}
        self.commit |= {"standby": False, **evidence}

    def about(self, op):
        return {"type": "x-hold", "op": op, "sender": S, "hold_id": self.id}

    async def say(self, where, request):
        async def yes(_):
            return room.Answer("yes", self.ends)

        reply, _ = await where.answer(request, H, S, "127.0.0.1", yes, lambda: 2**40, lambda: self.now)
        return reply and reply["state"]

    def stage(self, where):
        return upload.stage(where, H, S, self.ask, self.offer, lambda: 2**40, lambda: self.now)

    def is_busy(self, where):
        with pytest.raises(Declined, match="busy"), self.stage(where):
            pass
        return True

    def files(self):
        return [f.suffix for f in self.a._private()]

    async def send(self, writer, then=None, at=None, data=None):
        """Sends the rest, and does `then` once `at` bytes are here."""
        two, data = self, data or self.raw

        class At(Stream):
            async def read(self, n):
                nonlocal then
                if then and self.read_from.tell() + writer_began == at:
                    act, then = then, None
                    await act()
                return await super().read(min(n, 16))

        writer_began = writer.offset
        prefix = blake3(data[:writer_began]) if writer_began else None
        stream = At(data[writer_began:] + blake3(data).digest())
        await writer.receive(Header("t", "0", writer_began, self.size - writer_began), stream, two.item, prefix)


def test_two_processes_never_write_one_upload(tmp_path, monkeypatch):
    """Else `commit` says `held` for a file with a hole, and the sender deletes its own."""

    async def run():
        two = Two(tmp_path)
        assert await two.say(two.a, two.ask) == "reserved" and await two.say(two.b, two.ask) == "reserved"
        assert two.a.taken(two.now)[0] == 1

        async def other():
            here = writer.path.read_bytes()
            assert len(here) == 512 and two.is_busy(two.b) and writer.path.read_bytes() == here
            with pytest.raises(Declined, match="busy"), upload.stage(two.b, H, S, two.ask, two.offer, lambda: 0):
                pass
            # That one charged for the whole rest. It still leaves the placement.
            totals, placed = two.b._load()
            placed[0]["received"] = 3 * two.size
            two.b._store(totals, placed)
            assert await two.say(two.b, two.about("status")) == "partial"
            with monkeypatch.context() as patch:

                def unreadable(p):
                    raise OSError("lock unavailable")

                patch.setattr(two.b, "_claim", unreadable)
                assert await two.say(two.b, two.about("status")) == "partial"

        with two.stage(two.a) as writer:
            await two.send(writer, other, 512)
            assert two.is_busy(two.b) and await two.say(two.b, two.commit) == "partial"
        assert await two.say(two.b, two.commit) == "held" and writer.path.read_bytes() == two.raw
        with pytest.raises(Declined, match="unauthorized"), two.stage(two.a):
            pass
        assert sorted(two.files()) == [".lock", ".sealed"]
        assert await two.say(two.a, two.about("stop")) == "stopped" and not two.files()

    asyncio.run(run())


def test_another_process_goes_on_where_the_first_one_ended(tmp_path):
    async def run():
        two = Two(tmp_path)
        assert await two.say(two.a, two.ask) == "reserved"

        async def breaks():
            raise OSError("reset")

        with pytest.raises(OSError, match="reset"), two.stage(two.a) as writer:
            await two.send(writer, breaks, 512)
        with two.stage(two.b) as writer:
            assert writer.offset == 512 and two.is_busy(two.a)
            await two.send(writer)
        assert await two.say(two.a, two.commit) == "held" and writer.path.read_bytes() == two.raw

    asyncio.run(run())


@pytest.mark.parametrize("end", ["stop", "drop", "switch", "deadline"])
@pytest.mark.parametrize("silent", [False, True])
def test_an_upload_ends_when_another_process_ends_its_placement(tmp_path, end, silent):
    async def run():
        two = Two(tmp_path)
        assert await two.say(two.a, two.ask) == "reserved"

        async def ends():
            if silent:
                await asyncio.sleep(1.3)  # so that all it has is saved, and nothing else makes it look
            if end == "stop":
                # Windows keeps a file that is open, and then the answer is `pending`.
                assert await two.say(two.b, two.about("stop")) == ("pending" if os.name == "nt" else "stopped")
            elif end == "drop":
                two.b.free(S, two.id)
            elif end == "switch":
                two.b.open(None)
            else:
                two.b.taken(two.ends)
            if silent:
                await asyncio.sleep(60)

        began = perf_counter()
        with two.stage(two.a) as writer, pytest.raises(ItemFailed, match="not_saved"):
            await asyncio.wait_for(two.send(writer, ends, 512), 10)
        assert perf_counter() - began < 8  # by itself, and not by the limit above
        assert two.b.taken(two.now) == (0, 0) and not two.files()
        if end != "switch":
            assert await two.say(two.b, two.ask) == "reserved"
            with two.stage(two.b) as again:
                assert again.path != writer.path and two.is_busy(two.a)
                await two.send(again)
            assert await two.say(two.a, two.commit) == "held" and again.path.read_bytes() == two.raw

    asyncio.run(run())


def test_stop_while_waiting_for_the_upload_header(tmp_path):
    from types import SimpleNamespace
    from peerdrop_py.v2 import hello, persistent, receive
    from peerdrop_py.v2.negotiated import Negotiated

    async def run():
        two = Two(tmp_path)
        assert await two.say(two.a, two.ask) == "reserved"

        async def say(message):
            if message["type"] == "accept":
                two.b.free(S, two.id)

        admitted = []
        peer = SimpleNamespace(room=two.a, id=H, hold_free=lambda: 2**40, ask=None, let_in=admitted.append)
        conn = SimpleNamespace(paths=lambda: [], remote_id=lambda: SimpleNamespace(to_bytes=lambda: bytes.fromhex(S)))
        control = SimpleNamespace(say=say, hear=asyncio.Event().wait)
        serving = receive.Serving(peer, conn, control, persistent.Inbox())
        serving.agreed(Negotiated(S, hello.ours(), hello.ours()))
        taking = serving.upload(two.offer | {"transfer_id": "t"}, two.ask)
        assert await asyncio.wait_for(taking, 5) == (False, None)
        assert admitted == [conn]
        assert two.b.taken(two.now) == (0, 0) and not two.files()

    asyncio.run(run())


@pytest.mark.parametrize("case", ["one slept", "all slept", "both awake"])
def test_idle_time_counts_once_and_only_while_somebody_looks(tmp_path, monkeypatch, case):
    from types import SimpleNamespace

    clock = SimpleNamespace(seconds=0)
    clock.monotonic = lambda: clock.seconds
    monkeypatch.setattr(room, "time", clock)
    monkeypatch.setattr(upload, "time", clock)

    async def run():
        two = Two(tmp_path)
        assert await two.say(two.a, two.ask) == "reserved"

        def idle(where, seconds):
            clock.seconds = seconds
            _, placed = where._load(two.now)
            return placed[0]["idle"] if placed else room.LASTS

        class Slow(Stream):
            async def read(self, n):
                clock.seconds += 100
                return await super().read(min(n, 50))

        with two.stage(two.a) as writer:
            if case == "one slept":
                assert idle(two.b, 0) == 0
                stream = Slow(two.raw + blake3(two.raw).digest())
                await writer.receive(Header("t", "0", 0, two.size), stream, two.item, None)
                used = two.a._load()[1][0]["idle"]  # of the process that received
                assert clock.seconds > 1000 and idle(two.b, clock.seconds) == used
                assert idle(two.b, clock.seconds + 30) == used + 30_000  # only now it stands still
                return
        if case == "all slept":
            assert idle(two.a, 0) == 0 and idle(two.a, 100_000) <= 60_000
            return
        for at in range(0, 600, 30):  # each looks every 30 s, then one of them dies
            idle(two.a, at)
            idle(two.b, at + 10)
        assert 540_000 <= idle(two.b, 610) <= 610_000
        for at in range(640, 960, 30):
            idle(two.b, at)
        assert idle(two.b, 960) == room.LASTS and not two.files()

    asyncio.run(run())


def test_a_cut_that_fails_closes_the_file(tmp_path, monkeypatch):
    opened, normal = [], type(tmp_path).open

    class Uncut(FileIO):
        def truncate(self, size=None):
            raise OSError("no cut")

    def uncut(path, mode="r", *args, **kwargs):
        if mode != "r+b":
            return normal(path, mode, *args, **kwargs)
        opened.append(Uncut(path, mode))
        return opened[-1]

    async def run():
        two = Two(tmp_path)
        assert await two.say(two.a, two.ask) == "reserved"
        with monkeypatch.context() as m, pytest.raises(OSError, match="no cut"):
            m.setattr(type(tmp_path), "open", uncut)
            with two.stage(two.a):
                pass
        assert [f.closed for f in opened] == [True]
        with two.stage(two.b) as writer:
            await two.send(writer)

    asyncio.run(run())


def test_a_drive_without_locks_takes_no_upload(tmp_path, monkeypatch):
    from peerdrop_py.v2 import code

    async def run():
        two = Two(tmp_path)
        assert await two.say(two.a, two.ask) == "reserved"
        lock = code._try_lock

        def unknown(fd):
            if os.fstat(fd).st_ino != os.stat(two.a.lock.file).st_ino:
                raise OSError("no locks here")
            lock(fd)

        with monkeypatch.context() as patch:
            patch.setattr(code, "_try_lock", unknown)
            with pytest.raises(Declined, match="storage_full"), two.stage(two.a):
                pass
        assert not two.files() and await two.say(two.a, two.about("status")) == "reserved"
        # An error is no reason to take the lock of another process away.
        with two.stage(two.a):
            with monkeypatch.context() as patch:
                patch.setattr(code, "_try_lock", unknown)
                with pytest.raises(Declined, match="storage_full"), two.stage(two.b):
                    pass
            assert ".lock" in two.files() and two.is_busy(two.b)
        assert await two.say(two.a, two.about("stop")) == "stopped" and not two.files()
        # What a crash left goes at the next start.
        (two.a.folder / ("0" * 32 + ".lock")).touch()
        start = asyncio.create_task(two.b.maintain())
        await asyncio.sleep(0)
        start.cancel()
        assert not two.files()

    asyncio.run(run())
