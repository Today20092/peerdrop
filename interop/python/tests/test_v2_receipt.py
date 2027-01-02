"""What a receiver still knows after a crash, and tells a sender that did not hear it (§9.3 to
§9.5)."""

import asyncio
import errno
import json
import os
import subprocess
import sys
import threading
from contextlib import suppress
from pathlib import Path
from types import SimpleNamespace
from weakref import WeakValueDictionary

import live
import pytest
from iroh import iroh_ffi as iroh
from peerdrop_py import rules
from peerdrop_py.peer import Peer, Store
from peerdrop_py.rules import Lost, Malformed
from peerdrop_kit.script import play
from peerdrop_py.v2 import code, frames, hello, pickup, receive, route, send
from peerdrop_py.v2.pull import fetch
from test_peer import run, tree
from test_v2_code import without_a_token
from test_v2_pair import until


class Died(BaseException):
    """The process ends here."""


async def yes(offer):
    return True


class Devices:
    """A receiver that can die, and a sender."""

    def __init__(self, home):
        self.home = home
        (home / "src").mkdir()

    async def __aenter__(self):
        await self.start()
        self.b = await Peer.open(self.home / "b")
        return self

    async def __aexit__(self, *_):
        await self.stop()
        await self.b.endpoint.close()

    async def start(self):
        self.a = a = await Peer.open(self.home / "a", True)
        a.inbox, a.ask = self.home / "in", yes
        self.serving = asyncio.create_task(a.serve())

    async def stop(self):
        self.serving.cancel()
        await asyncio.gather(self.serving, *self.a.serving, return_exceptions=True)
        await self.a.endpoint.close()

    async def restart(self):
        await self.stop()
        await self.start()

    @property
    def link(self):
        addrs = without_a_token(self.a).addrs
        return rules.Link(self.a.id, "push", [], addrs, None)

    async def push(self, *names, **how):
        paths = [self.home / "src" / name for name in names]
        out = await send.push(self.b, self.link, paths, delivery="d", **how)
        return {i["path"]: i["status"] for i in out["items"]}

    async def check(self, by=None):
        """Once the receiver found out itself what it knows."""
        while (status := await send.check(by or self.b, self.link, "d"))["state"] == "active":
            await asyncio.sleep(0.01)
        return status


@pytest.mark.parametrize("ranges", [False, True])
@pytest.mark.parametrize("point", ["before the name", "before the note", "before the answer"])
def test_a_crash_around_the_final_name(tmp_path, monkeypatch, point, ranges):
    """It makes no second file, and `delivery_check` tells what the disk proves."""

    async def go():
        async with Devices(tmp_path) as both:
            content = b"hello" * 10_000
            (tmp_path / "src" / "a.txt").write_bytes(content)
            append, noted = Store.append, []

            def dies(store, kind, key, value):
                if noted:
                    raise Died  # a dead process writes nothing more
                intends = kind == "intents"
                saves = kind == "deliveries" and value.get("status") == "saved"
                if intends and point == "before the name" or saves:
                    noted.append(asyncio.create_task(both.a.endpoint.close()))
                    if point != "before the note":
                        append(store, kind, key, value)
                    raise Died
                append(store, kind, key, value)

            # A receiver that dies leaves its state as it was: nothing cleans up behind it.
            with monkeypatch.context() as dying:  # `undo` would also undo what conftest.py patches
                dying.setattr(Store, "append", dies)
                dying.setattr(Peer, "_reconcile", lambda *_: asyncio.sleep(0))
                assert set((await both.push("a.txt", digests=ranges)).values()) == {"unconfirmed"}
            assert noted
            # Finish the simulated crash before reusing the receiver's identity.
            # stop() also closes the endpoint, but the first close runs in a task.
            await asyncio.gather(*noted)
            await both.restart()
            saved = point != "before the name"
            assert tree(tmp_path / "in").get("a.txt") == (content if saved else None)
            status = await both.check()
            assert status["state"] == "ended"
            want = "saved" if saved else "unconfirmed"
            assert [i["status"] for i in status["items"].values()] == [want]
            assert await both.push("a.txt", digests=ranges) == {"a.txt": "saved"}
            assert tree(tmp_path / "in") == {"a.txt": content}
            await until(lambda: not both.a.store.all("intents"))  # names do not stay

    run(go())


def test_a_fetch_after_a_crash(tmp_path, monkeypatch):
    """It makes no second file, and the share counts one use."""

    async def go():
        async with Devices(tmp_path) as both:
            (tmp_path / "src" / "a.txt").write_text("hello")
            link = both.a.issue("pull", tmp_path / "src" / "a.txt", max_uses=1)
            append, closing = Store.append, []

            def dies(store, kind, key, value):
                saves = kind == "deliveries" and value.get("status") == "saved"
                if saves and store is both.b.store:
                    closing.append(asyncio.create_task(both.b.endpoint.close()))
                    raise Died
                append(store, kind, key, value)

            into = tmp_path / "in"
            with monkeypatch.context() as dying, suppress(Died):
                dying.setattr(Store, "append", dies)
                assert not (await fetch(both.b, link, into))["items"]
            assert tree(into) == {"a.txt": b"hello"}
            await asyncio.gather(*closing)
            both.b = await Peer.open(tmp_path / "b")
            out = await fetch(both.b, link, into)
            assert [i["status"] for i in out["items"]] == ["saved"], out
            assert tree(into) == {"a.txt": b"hello"}

    run(go())


@pytest.mark.parametrize("fetched", [False, True])
def test_a_delivery_goes_on_in_another_folder(tmp_path, fetched):
    """Without a token the folder is no part of it: what is saved stays where it is (§9.4)."""

    async def go():
        async with Devices(tmp_path) as both:
            src = tmp_path / "src"
            (src / "a.txt").write_text("a")
            (src / "b.txt").write_text("b")
            both.a.shared = src
            link = both.link

            async def take(into, *names):
                async def choose(offer):
                    return {i["id"] for i in offer["items"] if i["path"].endswith(names)}

                if not fetched:
                    both.a.inbox, both.a.ask = tmp_path / into, choose
                    return await both.push("a.txt", "b.txt", digests=True)
                out = await fetch(both.b, link, tmp_path / into, delivery=known, choose=choose)
                ends = {i["path"].split("/")[-1]: i["status"] for i in out["items"]}
                return ends | {"delivery": out["delivery_id"]}

            known = None
            first = await take("in", "a.txt")
            known = first.pop("delivery", None)
            assert first == {"a.txt": "saved", "b.txt": "skipped"}
            second = await take("other", "b.txt")
            assert second.pop("delivery", None) == known
            assert second == {"a.txt": "saved", "b.txt": "saved"}
            names = [{p.split("/")[-1] for p in tree(tmp_path / i)} for i in ("in", "other")]
            assert names == ([{"src", "a.txt"}, {"src", "b.txt"}] if fetched else [{"a.txt"}, {"b.txt"}])

    run(go())


def test_no_route_is_said_after_what_no_new_try_can_mend(tmp_path, monkeypatch):
    async def reached(conn, within, allowed):
        return allowed.__name__ == "control_on"

    monkeypatch.setattr(route, "reached", reached)
    hi = {"protocol": 2, "capabilities": [], "limits": hello.OURS, "route_policy": "auto"}
    steps = [{"connect": True}, {"say": {"type": "hello", **hi}}, {"hear": {"type": "hello"}}]
    for path, reason in [("../a", "unsupported"), ("a", "route_policy")]:
        item = {"id": "1", "kind": "file", "path": path, "size": 1}
        steps += [
            {"say": {"type": "offer", "transfer_id": reason, "items": [item]}},
            {"hear": {"type": "decline", "reason": reason}},
        ]
    steps = [{"on": "a", **step} for step in steps]
    play({"name": "route", "role": "acceptor", "setup": {}, "steps": steps}, tmp_path, v2=True)


def test_an_offer_that_nobody_answers_was_not_declined(tmp_path, monkeypatch):
    """§6.4: the sender hears `no_answer`, and the same delivery may come again."""

    async def nobody(offer):
        await asyncio.Event().wait()

    async def go():
        async with Devices(tmp_path) as both:
            file = tmp_path / "src" / "a.txt"
            file.write_text("hello")
            both.a.ask = nobody
            with monkeypatch.context() as short:
                short.setattr(frames, "ANSWER", 0.2)
                out = await send.push(both.b, both.link, [file], delivery="d")
            assert out["declined"] == "no_answer"
            assert not tree(tmp_path / "in")
            both.a.ask = yes
            assert await both.push("a.txt") == {"a.txt": "saved"}

    run(go())


def test_the_sender_may_ask(tmp_path, monkeypatch):
    """In one answer or in pages, and nobody else learns a thing (§9.5)."""

    async def go():
        async with Devices(tmp_path) as both:
            names = [f"{n}.txt" for n in range(9)]
            for name in names:
                (tmp_path / "src" / name).write_text(name)
            assert (await both.check())["state"] == "unknown"
            monkeypatch.setitem(hello.OURS, "max_items_per_page", 4)
            assert set((await both.push(*names)).values()) == {"saved"}
            before = tree(tmp_path / "in")
            status = await both.check()
            assert status["state"] == "ended" and len(status["items"]) == 9
            assert {i["status"] for i in status["items"].values()} == {"saved"}
            stranger = await Peer.open(tmp_path / "c")
            assert await both.check(by=stranger) == {"state": "unknown", "items": {}}
            await stranger.endpoint.close()
            both.a.store.remove("deliveries", [both.b.id, "d"])
            assert (await both.check())["state"] == "unknown"
            assert tree(tmp_path / "in") == before

    run(go())


def test_a_cut_transfer_still_says_how_each_item_ended(tmp_path, monkeypatch):
    """`unknown` is for what a crash leaves open (§9.3). It would make the sender's person decide."""
    real = send.Sending._send_body

    async def cut(self, stream, source, hasher, size, *rest):
        if size < 100:
            return await real(self, stream, source, hasher, size, *rest)
        await until(lambda: (tmp_path / "in" / "small").exists())
        self.conn.close(0, b"")
        raise Lost

    async def go():
        async with Devices(tmp_path) as both:
            for name, size in (("big", 100_000), ("left", 1), ("small", 1)):
                (tmp_path / "src" / name).write_bytes(b"x" * size)

            async def without_left(offer):
                return {i["id"] for i in offer["items"] if i["path"] != "left"}

            both.a.ask = without_left
            with monkeypatch.context() as line:
                line.setattr(send.Sending, "_send_body", cut)
                await both.push("big", "left", "small")
            status = await both.check()
            ends = sorted((i["status"], i.get("reason")) for i in status["items"].values())
            assert ends == [("failed", "not_received"), ("saved", None), ("skipped", None)]
            both.a.ask = yes
            assert await both.push("big", "left", "small") == dict.fromkeys(("big", "left", "small"), "saved")
            assert len(tree(tmp_path / "in")) == 3

    run(go())


def test_a_cut_while_accepting_a_folder_leaves_a_result(tmp_path, monkeypatch):
    say = receive.Serving._say_all

    async def cut(self, message, entries, offer):
        await say(self, message, entries, offer)
        if message["type"] == "accept":
            raise Lost

    async def go():
        async with Devices(tmp_path) as both:
            (tmp_path / "src" / "empty").mkdir()
            monkeypatch.setattr(receive.Serving, "_say_all", cut)
            await both.push("empty")
            status = await both.check()
            assert [(i["status"], i.get("reason")) for i in status["items"].values()] == [("failed", "not_received")]

    run(go())


def test_a_skipped_result_must_be_stored_before_the_reply(tmp_path, monkeypatch):
    async def go():
        async with Devices(tmp_path) as both:
            for name in ("a", "b"):
                (tmp_path / "src" / name).write_text(name)
            append = Store.append

            def full(store, kind, key, value):
                if kind == "deliveries" and value.get("status") == "skipped":
                    raise OSError(errno.ENOSPC, "no room")
                append(store, kind, key, value)

            async def first(offer):
                return {offer["items"][0]["id"]}

            both.a.ask = first
            monkeypatch.setattr(Store, "append", full)
            assert set((await both.push("a", "b")).values()) == {"unconfirmed"}
            assert sorted(i["status"] for i in (await both.check())["items"].values()) == ["saved", "unconfirmed"]

    run(go())


@pytest.mark.parametrize("stays_full", [False, True])
def test_a_saved_file_whose_result_cannot_be_written_is_not_called_failed(tmp_path, monkeypatch, stays_full):
    """It is there, so the sender asks again and no second copy comes (§9.3)."""

    async def go():
        async with Devices(tmp_path) as both:
            (tmp_path / "src" / "a.txt").write_text("hello")
            append, refused = Store.append, []

            def full(store, kind, key, value):
                if kind == "deliveries" and "status" in value and (stays_full or not refused):
                    refused.append(value)
                    raise OSError(errno.ENOSPC, "no room")
                append(store, kind, key, value)

            with monkeypatch.context() as disk:
                disk.setattr(Store, "append", full)
                async with asyncio.timeout(20):
                    assert await both.push("a.txt") == {"a.txt": "unconfirmed"}
                    await asyncio.gather(*both.a.serving, return_exceptions=True)
            assert refused and tree(tmp_path / "in") == {"a.txt": b"hello"}
            status = await both.check()
            assert [i["status"] for i in status["items"].values()] == ["saved"]
            assert await both.push("a.txt") == {"a.txt": "saved"}
            assert tree(tmp_path / "in") == {"a.txt": b"hello"}

    run(go())


def test_a_delivery_that_runs_is_not_forgotten(tmp_path):
    """A person may take minutes to answer a retry, and many others can come meanwhile."""

    async def go():
        async with Devices(tmp_path) as both:
            (tmp_path / "src" / "a.txt").write_text("a")
            (tmp_path / "src" / "b.txt").write_text("b")
            answer, asked = asyncio.Event(), []

            async def only_a(offer):
                return {i["id"] for i in offer["items"] if i["path"] == "a.txt"}

            async def waits(offer):
                asked.append(offer)
                await answer.wait()
                return True

            both.a.ask = only_a
            assert await both.push("a.txt", "b.txt") == {"a.txt": "saved", "b.txt": "skipped"}
            record = both.a.store.file("deliveries", [both.b.id, "d"])
            os.utime(record, (1, 1))
            both.a.ask = waits
            retry = asyncio.create_task(both.push("a.txt", "b.txt"))
            await until(lambda: asked)
            assert (await send.check(both.b, both.link, "d"))["state"] == "active"
            for n in range(500):
                file = both.a.store.file("deliveries", ["other", str(n)])
                file.write_text("{}")
            both.a._remember("other", "last", "", {})
            assert record.exists()
            answer.set()
            assert set((await retry).values()) == {"saved"}
            assert set(tree(tmp_path / "in")) == {"a.txt", "b.txt"}

    run(go())


def test_good_pages_count_though_a_later_one_is_broken():
    def page(n, **wrong):
        head: dict = {"type": "delivery_status", "delivery_id": "d", "state": "ended"}
        head |= {"snapshot_blake3": "00" * 32, "total_pages": 3, "page_index": n}
        return head | {"items": [{"id": str(n), "status": "saved"}]} | wrong

    class Says:
        def __init__(self, *pages, most=hello.OURS["max_total_items"]):
            self.pages = list(pages)
            self.negotiated = SimpleNamespace(limits={"max_total_items": most})

        async def hear(self, within):
            if not self.pages:
                raise Lost
            return self.pages.pop(0)

    async def go():
        for pages in [page(0), page(1)], [page(0), page(1), page(2, total_pages=4)]:
            assert await send.statuses(Says(*pages), "d") == [page(0), page(1)]
        with pytest.raises(Malformed):
            await send.statuses(Says(page(1)), "d")
        limited = Says(page(0), page(1), page(2), most=2)
        assert await send.statuses(limited, "d") == [page(0), page(1)]

    run(go())


class Stuck:
    """A file that gives its first `part` bytes, and then waits until `go` is set."""

    def __init__(self, file, part, go):
        self.file, self.left, self.go = file, part, go

    def read(self, n=-1):
        if self.left <= 0:
            self.go.wait(30)
            return b""
        data = self.file.read(min(n, self.left) if n >= 0 else self.left)
        self.left -= len(data)
        return data

    def __getattr__(self, name):
        return getattr(self.file, name)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.file.close()


class Slow(Stuck):
    """Goes on with the rest once `go` is set."""

    def read(self, n=-1):
        if self.left > 0:
            return super().read(n)
        self.go.wait(30)
        return self.file.read(n)


def test_a_retry_at_a_second_process_is_busy_while_the_first_receives(tmp_path, monkeypatch):
    """§9.4: one attempt at a delivery runs at a time, also if two processes serve one store."""
    part, size, go_on = 1 << 20, 3 << 20, threading.Event()
    offering, stuck = send.offering, []
    monkeypatch.setattr(receive, "TURN", 0.3)

    async def first_is_stuck(*args, **kw):
        sending = await offering(*args, **kw)
        if not stuck:
            stuck.append(True)
            for id, opener in list(sending.sources.items()):
                sending.sources[id] = lambda opener=opener: Slow(opener(), part, go_on)
        return sending

    async def go():
        content = os.urandom(size)
        async with Devices(tmp_path) as both:
            (tmp_path / "src" / "big").write_bytes(content)
            monkeypatch.setattr(send, "offering", first_is_stuck)
            # As another process would: its own `Peer`, with a key that tells the two apart.
            other = await Peer.open(tmp_path / "other", True)
            other.store, other.inbox, other.ask = Store(both.a.store.home), both.a.inbox, yes
            serving = asyncio.create_task(other.serve())
            link = rules.Link(other.id, "push", [], without_a_token(other).addrs, None)
            try:
                first = asyncio.create_task(both.push("big"))
                files = (tmp_path / "in").rglob
                await until(lambda: any(f.stat().st_size >= part for f in files("*") if f.is_file()))
                assert (await send.check(both.b, link, "d"))["state"] == "active"
                out = await send.push(both.b, link, [tmp_path / "src" / "big"], delivery="d")
                assert out["declined"] == "busy"
                go_on.set()
                assert await first == {"big": "saved"}
                # Now it is free, and the second process knows how the first one ended.
                again = await send.push(both.b, link, [tmp_path / "src" / "big"], delivery="d")
                assert [i["status"] for i in again["items"]] == ["saved"]
            finally:
                go_on.set()
                serving.cancel()
                await asyncio.gather(serving, *other.serving, return_exceptions=True)
                await other.endpoint.close()
        assert tree(tmp_path / "in") == {"big": content}

    run(go())


async def serve_until_killed(home: Path):
    """What the second process of the next test does: it serves the store in `home`, by a key of its own."""
    setattr(iroh, "EndpointOptions", live.loopback_options)  # as conftest.py does
    me = await Peer.open(home.parent / "other", True)
    me.store, me.inbox, me.ask = Store(home), home.parent / "in", yes
    print(json.dumps([me.id, without_a_token(me).addrs]), flush=True)
    await me.serve()


def second_process(*args) -> subprocess.Popen:
    here = Path(__file__).resolve()
    env = os.environ | {"PYTHONPATH": os.pathsep.join([str(here.parent), str(here.parents[1])])}
    return subprocess.Popen([sys.executable, str(here), *map(str, args)], env=env, stdout=subprocess.PIPE)


def test_a_killed_process_leaves_its_turn_to_another(tmp_path, monkeypatch):
    """The system frees its lock. The retry is busy before that, and then goes on with the partial file."""
    part, never = 1 << 20, threading.Event()
    offering, offered = send.offering, []
    monkeypatch.setattr(receive, "TURN", 1)

    async def first_is_stuck(*args, **kw):
        sending = await offering(*args, **kw)
        offered.append(sending)
        if len(offered) == 1:
            for id, opener in list(sending.sources.items()):
                sending.sources[id] = lambda opener=opener: Stuck(opener(), part, never)
        return sending

    async def go():
        content = os.urandom(3 << 20)
        async with Devices(tmp_path) as both:
            (tmp_path / "src" / "big").write_bytes(content)
            monkeypatch.setattr(send, "offering", first_is_stuck)
            process = second_process("serve", both.a.store.home)
            try:
                assert process.stdout
                id, addrs = json.loads(await asyncio.to_thread(process.stdout.readline))
                link = rules.Link(id, "push", [], addrs, None)
                cut = asyncio.create_task(send.push(both.b, link, [tmp_path / "src" / "big"], delivery="d"))
                files = (tmp_path / "in").rglob
                await until(lambda: any(f.stat().st_size >= part for f in files("*") if f.is_file()))
                assert (await send.check(both.b, both.link, "d"))["state"] == "active"
                out = await send.push(both.b, both.link, [tmp_path / "src" / "big"], delivery="d")
                assert out["declined"] == "busy"
            finally:
                process.kill()
                process.communicate()
            assert (await send.check(both.b, both.link, "d"))["state"] == "ended"
            again = await send.push(both.b, both.link, [tmp_path / "src" / "big"], delivery="d")
            assert [i["status"] for i in again["items"]] == ["saved"]
            assert sum(again["resumed"].values()) >= part // 2
            never.set()
            cut.cancel()
            await asyncio.gather(cut, return_exceptions=True)
        assert tree(tmp_path / "in") == {"big": content}
        assert not list((both.a.store.home / "turns").iterdir())

    run(go())


def test_a_lock_that_another_process_holds_is_no_drive_without_locks(tmp_path):
    """On Windows EINVAL counts as "no locks", so a lock that is held has to say something else."""
    file = tmp_path / "turns" / "a.lock"
    process = second_process("hold", file)
    try:
        assert process.stdout and process.stdout.readline().strip() == b"held"
        fd = os.open(file, os.O_RDWR)
        with pytest.raises((BlockingIOError, PermissionError)) as busy:
            code._try_lock(fd)
        os.close(fd)
        assert busy.value.errno == (errno.EACCES if os.name == "nt" else errno.EWOULDBLOCK)
        # A descriptor of this process that closes frees nothing: the lock is of the open file.
        assert code.Turn(file).taken() and code.Turn(file).taken()
        assert code.Turn(file)._claim() is None
        if os.name == "nt":  # nobody can delete it, so no third one gets a file of its own
            with pytest.raises(PermissionError):
                file.unlink()
    finally:
        process.kill()
        process.communicate()
    assert not code.Turn(file).taken() and file.exists()  # a look lets it be
    fd = code.Turn(file)._claim()
    assert fd is not None
    code.Turn(file)._free(fd)
    assert not file.exists()


def test_turns_end_however_an_attempt_does(tmp_path, monkeypatch):
    def turn(name="a"):
        return code.Turn(tmp_path / "turns" / f"{name}.lock")

    async def go():
        assert not turn().taken() and not (tmp_path / "turns").exists()
        first, second = turn(), turn()
        await first.acquire()
        async with turn("b"):  # another delivery
            pass
        waits = asyncio.create_task(second.acquire())
        await asyncio.sleep(0.15)
        assert second.locked() and not waits.done()
        waits.cancel()
        await asyncio.gather(waits, return_exceptions=True)
        assert not second.locked()
        # One time for the attempt of this process, and then for that of another.
        await asyncio.wait_for(asyncio.Lock.acquire(second), 1)
        asyncio.get_running_loop().call_later(0.4, asyncio.Lock.release, second)
        start = asyncio.get_running_loop().time()
        with pytest.raises(TimeoutError):
            async with asyncio.timeout(0.7):
                await second.acquire()
        assert asyncio.get_running_loop().time() - start < 1
        first.release()
        # Looks only delay an attempt.
        over = threading.Event()

        def look():
            while not over.wait(0.0002):
                turn().taken()

        looking = asyncio.create_task(asyncio.to_thread(look))
        try:
            for _ in range(100):
                async with asyncio.timeout(pickup.A_LOOK), second:
                    pass
        finally:
            over.set()
            await looking
        await first.acquire()
        first.release()
        assert not list((tmp_path / "turns").iterdir())

        def fails(_):
            raise OSError(errno.EIO, "the drive fails")

        monkeypatch.setattr(code, "_try_lock", fails)
        with pytest.raises(rules.Declined, match="busy"):
            await first.acquire()
        assert not first.locked()

    run(go())


@pytest.mark.parametrize("says", [errno.ENOLCK, errno.EINVAL])
def test_a_drive_without_locks_holds_off_this_process_only(tmp_path, monkeypatch, says):
    def none(_):
        raise OSError(says, "no locks here")

    async def go():
        async with Devices(tmp_path) as both:
            (tmp_path / "src" / "a.txt").write_text("a")
            monkeypatch.setattr(code, "_try_lock", none)
            if says == errno.EINVAL and os.name != "nt":  # there it means something else
                out = await send.push(both.b, both.link, [tmp_path / "src" / "a.txt"], delivery="d")
                assert out["declined"] == "busy"
                return
            assert await both.push("a.txt") == {"a.txt": "saved"}
            assert (await both.check())["state"] == "ended"
            assert await both.push("a.txt") == {"a.txt": "saved"}
            assert tree(tmp_path / "in") == {"a.txt": "a".encode()}

    run(go())


def test_an_old_lock_file_goes_unless_its_delivery_runs(tmp_path):
    (turns := tmp_path / "turns").mkdir()
    free, held, new = (turns / f"{name}.lock" for name in ("free", "held", "new"))
    free.touch()
    new.touch()
    process = second_process("hold", held)
    try:
        assert process.stdout and process.stdout.readline().strip() == b"held"
        for file in free, held:
            os.utime(file, (1, 1))
        Store(tmp_path)
        assert sorted(turns.iterdir()) == [held, new]
        assert code.Turn(held).taken()
    finally:
        process.kill()
        process.communicate()
    Store(tmp_path)
    assert list(turns.iterdir()) == [new]


@pytest.mark.parametrize("kind", ["deliveries", "manifests", "given"])
def test_what_runs_in_another_process_is_not_forgotten(tmp_path, kind):
    store = Store(tmp_path)
    peer = Peer.__new__(Peer)
    peer.store, peer._locks = Store(tmp_path), WeakValueDictionary()
    for n in range(3):
        store.append(kind, ["p", str(n)], {})
    runs = store.file(kind, ["p", "0"])
    os.utime(runs, (1, 1))

    async def go():
        async with peer._lock("p", "0", kind=kind):
            store.prune(kind, 1)
            assert runs.exists() and len(store.all(kind)) == 2
            assert len(list((tmp_path / "turns").iterdir())) == 1
        store.prune(kind, 1)
        assert not runs.exists()

    run(go())


def test_cleanup_holds_the_turn_and_spares_a_recent_retry(tmp_path, monkeypatch):
    store = Store(tmp_path)
    for n in range(2):
        store.append("deliveries", ["p", n], {})
        os.utime(store.file("deliveries", ["p", n]), (2 - n, 2 - n))
    old, retried = (store.file("deliveries", ["p", n]) for n in range(2))
    turn = code.Turn(store.file("turns", ["p", 0]).with_suffix(".lock"))
    unlink = Path.unlink

    def remove(file, **kwargs):
        if file == old:
            assert turn.taken()
            store.append("deliveries", ["p", 1], {"status": "saved"})
        unlink(file, **kwargs)

    monkeypatch.setattr(Path, "unlink", remove)
    store.prune("deliveries", 0)
    assert not old.exists() and retried.exists()


@pytest.mark.parametrize("policy, ends", [("direct_only", "paused"), ("private_only", "not_delivered")])
def test_a_lost_path_pauses_or_closes_and_the_file_goes_on(tmp_path, monkeypatch, policy, ends):
    """§5.2 step 3. The sender sees its paths as relays. Under `direct_only` control may stay
    there, so it pauses with `route_policy`; under `private_only` it may not, so it closes. Both
    have `pause`. The partial file stays, and a retry on a path that both allow finishes it."""
    part, size = 1 << 20, 3 << 20
    lost_to, release = [None], threading.Event()  # the receiver, once its paths look lost
    kinds, offering = route._kinds, send.offering

    async def stuck(*args, **kw):
        sending = await offering(*args, **kw)
        for id, opener in list(sending.sources.items()):
            sending.sources[id] = lambda opener=opener: Stuck(opener(), part, release)
        return sending

    def seen(conn):
        if lost_to[0] and conn.remote_id().to_bytes().hex() == lost_to[0]:
            return ["public_relay"] * len(conn.paths())
        return kinds(conn)

    monkeypatch.setattr(route, "_kinds", seen)

    async def lose_the_path(receiver):
        while not any(f.stat().st_size >= part for f in (tmp_path / "in").rglob("*") if f.is_file()):
            await asyncio.sleep(0.01)
        lost_to[0] = receiver.id

    async def go():
        async with Devices(tmp_path) as both:
            await both.b.endpoint.close()
            both.b = await Peer.open(tmp_path / "b", route_policy=policy)
            data = os.urandom(size)
            (tmp_path / "src" / "big").write_bytes(data)
            monkeypatch.setattr(send, "offering", stuck)
            first, _ = await asyncio.gather(both.push("big"), lose_the_path(both.a))
            assert first == {"big": ends}
            assert any((tmp_path / "in").rglob("*")), "what arrived is kept"
            release.set()
            lost_to[0] = None
            monkeypatch.setattr(send, "offering", offering)
            assert await both.push("big") == {"big": "saved"}
            assert (tmp_path / "in" / "big").read_bytes() == data

    try:
        run(go())
    finally:
        release.set()


def cut_manifest(token: bool) -> dict:
    """`a_cut_manifest_goes_on_after_a_restart` of scenarios-v2.json without the restart: the
    sender hangs up after three of four pages, and comes again. With `token` it proves one on
    page 0 of each attempt; without, it is a stranger on this network."""
    import copy

    from peerdrop_kit.script import SCENARIOS_V2

    base = next(s for s in SCENARIOS_V2 if s["name"] == "a_cut_manifest_goes_on_after_a_restart")
    hang_up = {"on": "a", "hang_up": True}  # the scenario crashes in its place
    steps = copy.deepcopy(base["steps"][:9] + [hang_up] + base["steps"][10:15])
    scenario = {"name": f"cut, token: {token}", "role": "acceptor", "setup": {}, "steps": steps}
    if token:
        scenario["setup"] = {"tokens": {"token": {"grant": "push", "target": "in"}}}
        for n in (1, 11):
            steps[n]["say"]["capabilities"].append("token")
            steps[n]["say"]["challenge"] = "5f" * 32
        for n in (3, 13):
            t = steps[n]["say"]["transfer_id"]
            steps[n]["say"]["auth"] = {"$prove": {"token": "token", "operation": "offer", "transfer_id": t}}
    else:
        steps[-1]["hear"]["next_item"] = 1  # nothing was kept
    return scenario


@pytest.mark.parametrize("token", [True, False])
def test_a_cut_manifest_is_kept_only_for_a_peer_that_may_send(tmp_path, token):
    """#60: a peer with a token goes on from the pages it sent; a stranger's pages are gone once
    its connection is, so declined or broken-off work leaves nothing behind."""
    play(cut_manifest(token), tmp_path, v2=True)


if __name__ == "__main__":
    what, at = sys.argv[1], Path(sys.argv[2])
    if what == "serve":
        asyncio.run(serve_until_killed(at))
    assert code.Turn(at)._claim() is not None
    print("held", flush=True)
    threading.Event().wait()
