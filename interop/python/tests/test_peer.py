"""Two of our own peers on this machine, and one that breaks the rules."""

import asyncio
import ipaddress
import os
import time

import pytest
from blake3 import blake3
from conftest import OWN
from iroh import iroh_ffi as iroh
from peerdrop_py import rules
from peerdrop_py.peer import AskPerson, Control, Declined, Peer, to_disk


def tree(folder):
    return {p.relative_to(folder).as_posix(): p.read_bytes() if p.is_file() else None for p in folder.rglob("*")}


@pytest.fixture
def album(tmp_path):
    folder = tmp_path / "src" / "album"
    (folder / "in" / "deep").mkdir(parents=True)
    (folder / "nothing").mkdir()
    (folder / "empty.txt").touch()
    (folder / "in" / "größe 日本.txt").write_text("hi", "utf-8")
    (folder / "in" / "deep" / "big.bin").write_bytes(os.urandom(3_000_000))
    return folder


class Pair:
    """A listening peer and a dialling one."""

    async def __aenter__(self):
        self.a = await Peer.open(self.home / "a", True)
        self.b = await Peer.open(self.home / "b")
        self.events = []
        self.a.report = self.b.report = self.events.append
        self.serving = asyncio.create_task(self.a.serve())
        return self

    def __init__(self, home):
        self.home = home

    async def __aexit__(self, *_):
        self.serving.cancel()
        await self.b.endpoint.close()
        await self.a.endpoint.close()


def run(coroutine):
    return asyncio.run(asyncio.wait_for(coroutine, 60))


def statuses(out):
    return {r["status"] for r in out["items"]}


def refuse_a_sync(monkeypatch, inbox, meanwhile=None) -> list:
    """The disk refuses to save the first unfinished file, and says yes from then on. `meanwhile` runs
    in the event loop before the refusal."""
    loop, fsync, refused = asyncio.get_running_loop(), os.fsync, []

    def refuses(fd):
        parts = [p for p in (inbox / rules.PARTIALS).glob("*.part") if "-tree" not in p.name]
        if not refused and any(os.path.samestat(os.fstat(fd), p.stat()) for p in parts):
            refused.append(True)
            if meanwhile:
                loop.call_soon_threadsafe(meanwhile)
                time.sleep(0.5)
            raise OSError("bad disk")
        fsync(fd)

    monkeypatch.setattr(os, "fsync", refuses)
    return refused


def test_the_peers_of_these_tests_listen_on_this_computer_only(tmp_path):
    async def go():
        async with Pair(tmp_path) as p:
            return p.a.endpoint.bound_sockets() + p.b.endpoint.bound_sockets()

    v6 = "[::1]" if ipaddress.ip_address("::1") in OWN else "[::]"  # without ::1, the fixture leaves IPv6 as it was
    assert {address.rpartition(":")[0] for address in run(go())} <= {"127.0.0.1", v6}


def test_push_repeat_and_conflict(tmp_path, album):
    async def go():
        async with Pair(tmp_path) as p:
            into = tmp_path / "in"
            link = p.a.issue("push", into)
            first = await p.b.push(link, [album])
            assert statuses(first) == {"saved"}
            assert tree(into / "album") == tree(album)
            assert [x.name for x in into.iterdir()] == ["album"]
            # Again: no second copy, also when nothing on the sender's side remembers it.
            again = await p.b.push(link, [album])
            assert again["delivery_id"] == first["delivery_id"] and statuses(again) == {"saved"}
            assert tree(into / "album") == tree(album)
            status = await p.b.check(link, first["delivery_id"])
            assert status["state"] == "ended" and len(status["items"]) == len(first["items"])
            assert (await p.b.check(link, "other"))["state"] == "unknown"
            # A changed file under the old id is refused; under a new id it is a second file.
            (album / "empty.txt").write_text("not empty")
            refused = await p.b.push(link, [album], delivery=first["delivery_id"])
            assert refused["declined"] == "delivery_conflict"
            await p.b.push(link, [album])
            assert (into / "album" / "empty (2).txt").read_text() == "not empty"
            assert (into / "album" / "empty.txt").read_bytes() == b""

    run(go())


def test_fetch_repeat_and_new(tmp_path, album):
    async def go():
        async with Pair(tmp_path) as p:
            into = tmp_path / "in"
            link = p.a.issue("pull", album)
            first = await p.b.fetch(link, into)
            assert statuses(first) == {"saved"} and tree(into / "album") == tree(album)
            again = await p.b.fetch(link, into)
            assert again["delivery_id"] == first["delivery_id"]
            assert tree(into / "album") == tree(album)
            (album / "new.txt").write_text("new")
            with pytest.raises(AskPerson):
                await p.b.fetch(link, into)
            assert statuses(await p.b.fetch(link, tmp_path / "other")) == {"saved"}

    run(go())


def test_wrong_tokens(tmp_path, album):
    async def go():
        async with Pair(tmp_path) as p:
            push, pull = p.a.issue("push", tmp_path / "in"), p.a.issue("pull", album)
            assert (await p.b.push(pull, [album]))["declined"] == "token_invalid"
            restricted = p.a.issue("push", tmp_path / "in", peer=p.a.id, expires_at=1)
            assert (await p.b.push(restricted, [album]))["declined"] == "token_invalid"
            with pytest.raises(Declined, match="token_invalid"):
                await p.b.fetch(push, tmp_path / "x")
            push.token = rules.new_token()
            assert (await p.b.push(push, [album]))["declined"] == "token_invalid"
            push.token = None
            assert (await p.b.push(push, [album]))["declined"] == "unauthorized"

    run(go())


def test_storage_full_and_cancel(tmp_path, album):
    async def go():
        async with Pair(tmp_path) as p:
            into = tmp_path / "in"
            link = p.a.issue("push", into)
            size = sum(f.stat().st_size for f in album.rglob("*") if f.is_file())
            p.a.free = lambda folder: size - 1
            full = await p.b.push(link, [album])
            assert full["declined"] == "storage_full" and statuses(full) == {"not_delivered"}
            p.a.free = lambda folder: size
            assert statuses(await p.b.push(link, [album])) == {"saved"}
            assert not p.a._room_held
            # A cancel by the sender: the receiver answers, and keeps no partial file.
            big = tmp_path / "src" / "huge.bin"
            big.write_bytes(os.urandom(60_000_000))
            p.a.free = lambda folder: 10**12
            sending = asyncio.create_task(p.b.push(link, [big]))
            while not list(into.glob(f"{rules.PARTIALS}/*")):
                await asyncio.sleep(0.01)
            p.b.cancel()
            assert statuses(await sending) == {"cancelled"}
            while (into / rules.PARTIALS).exists():  # the cancel may come after the resets
                await asyncio.sleep(0.01)
            assert [x.name for x in into.iterdir()] == ["album"]

    run(go())


def test_bad_streams(tmp_path):
    """A stranger's data streams: each item gets its own result and only good files are saved."""

    async def go():
        async with Pair(tmp_path) as p:
            into = tmp_path / "in"
            link = p.a.issue("push", into)
            conn, control = await p.b._dial(link)
            hello = await p.b._hello(control)
            good, bad = b"good", b"bad!"

            def file(id, **more):
                return {"id": id, "kind": "file", "path": f"{id}.txt", "size": 4} | more

            items = [
                file("ok"), file("wrong"), file("short"), file("reset"), file("length"),
                file("climbs", path="../x.txt"), {"id": "new", "kind": "hologram"},
                {"id": "pipe", "kind": "file", "path": "OK.TXT"},
                {"id": "t", "kind": "text", "text": "hello"},
            ]  # fmt: skip
            await control.send({
                "type": "offer", "protocol": 1, "transfer_id": "t1", "items": items,
                **p.b._auth(link, hello, "offer"),
            })  # fmt: skip
            accept = await control.receive(10)
            assert [i["id"] for i in accept["items"]] == [
                "ok", "wrong", "short", "reset", "length", "pipe", "t",
            ]  # fmt: skip

            async def stream(data, end=True):
                s = await conn.open_uni()
                if data:
                    await s.write_all(data)
                await (s.finish() if end else s.reset(1))

            digest = blake3(good).digest()
            await stream(rules.data_header("t1", "ok", 0, 4) + good + digest)
            await stream(rules.data_header("t1", "wrong", 0, 4) + bad + digest)
            await stream(rules.data_header("t1", "short", 0, 4) + good)
            await stream(b"", end=False)
            await stream(rules.data_header("t1", "length", 0, 5) + good + b"x" + digest)
            await stream(rules.data_header("t1", "pipe", 0, rules.UNKNOWN_LENGTH) + good + digest)
            complete = await control.receive(10)
            assert {r["id"]: r.get("reason", r["status"]) for r in complete["items"]} == {
                "ok": "saved", "wrong": "hash_mismatch", "short": "not_received",
                "reset": "not_received", "length": "not_received", "climbs": "skipped",
                "new": "skipped", "pipe": "saved", "t": "saved",
            }  # fmt: skip
            saved = {k: v for k, v in tree(into).items() if not k.startswith(rules.PARTIALS)}
            assert saved == {"ok.txt": good, "OK (2).TXT": good, "message.txt": b"hello"}
            conn.close(0, b"")

    run(go())


def test_broken_protocol(tmp_path):
    """Replayed proofs are declined, and a malformed frame ends the connection."""

    async def go():
        async with Pair(tmp_path) as p:
            link = p.a.issue("push", tmp_path / "in")
            conn, control = await p.b._dial(link)
            offer = {"type": "offer", "protocol": 1, "transfer_id": "t1",
                     "items": [{"id": "1", "kind": "dir", "path": "../no"}]}  # fmt: skip
            auth = p.b._auth(link, await p.b._hello(control), "offer")
            for reason in ("unsupported", "token_invalid"):
                await control.send(offer | auth)
                assert (await control.receive(10))["reason"] == reason
            await control.send({"type": "hello", "protocol": 7, "capabilities": []})
            assert (await control.receive(10))["reason"] == "unsupported"
            await control._send.write_all(b"\xff\xff\xff\xff")
            assert "by peer: 0" in await conn.closed()

            # A stranger who only probes learns nothing.
            conn = await p.b.endpoint.connect(
                iroh.EndpointAddr(iroh.EndpointId.from_string(link.peer), None, link.addrs),
                rules.ALPN,
            )
            control = Control(await conn.open_bi())
            await control.send({"type": "probe"})
            assert await control.receive(10) == {"type": "refused", "reason": "not_discoverable"}
            conn.close(0, b"")

    run(go())


def test_resume_and_damaged_partial(tmp_path):
    """A good partial file goes on; one with a damaged byte in the middle starts again."""

    async def go():
        async with Pair(tmp_path) as p:
            into = tmp_path / "in"
            link = p.a.issue("push", into)
            for name, flip, start in (("good", None, 150_000), ("damaged", 70_000, 0)):
                file = tmp_path / f"{name}.bin"
                file.write_bytes(os.urandom(200_000))
                part = bytearray(file.read_bytes()[:150_000])
                if flip:
                    part[flip] ^= 1
                partial = Peer._partial(into.resolve(), p.b.id, name, {"id": "1", "size": 200_000})
                partial.parent.mkdir(parents=True, exist_ok=True)
                partial.write_bytes(part)
                out = await p.b.push(link, [file], delivery=name)
                assert statuses(out) == {"saved"} and out["resumed"] == {"1": start}
                assert (into / file.name).read_bytes() == file.read_bytes()

    run(go())


def test_a_lost_connection_hides_no_refused_save(tmp_path, monkeypatch):
    """The disk may say yes the second time, and the bytes are gone all the same."""
    real, conns = Peer._take_files, []

    async def take_files(self, conn, inc):
        conns.append(conn)
        return await real(self, conn, inc)

    monkeypatch.setattr(Peer, "_take_files", take_files)

    async def go():
        async with Pair(tmp_path) as p:
            into, file = tmp_path / "in", tmp_path / "file.bin"
            file.write_bytes(os.urandom(200_000))
            refused = refuse_a_sync(monkeypatch, into, lambda: conns[0].close(0, b""))
            link = p.a.issue("push", into)
            try:
                out = await p.b.push(link, [file], delivery="d")
            except rules.Lost:
                out = await p.b.push(link, [file], delivery="d")
            assert refused and len(conns) == 2 and statuses(out) == {"saved"}
            assert out["resumed"] == {"1": 0}
            assert (into / file.name).read_bytes() == file.read_bytes()

    run(go())


def test_the_end_of_the_program_hides_no_refused_save(tmp_path):
    partial = tmp_path / "file.part"
    partial.write_bytes(b"x")

    def refuses():
        time.sleep(0.3)
        raise OSError("bad disk")

    async def go():
        saving = asyncio.create_task(to_disk(refuses, partial))
        await asyncio.sleep(0.1)
        assert not saving.done()

    run(go())
    assert not partial.exists()


@pytest.mark.skipif(os.name == "nt", reason="Windows takes the rights from the folder")
def test_records_are_private_in_a_folder_that_others_can_enter(tmp_path):
    from peerdrop_py.peer import Store

    tmp_path.chmod(0o755)
    store = Store(tmp_path)
    store.append("tokens", "one", {})
    store.rewrite("tokens", "two", [{}])
    assert [f.stat().st_mode & 0o077 for f in (tmp_path / "tokens").iterdir()] == [0, 0]


@pytest.mark.parametrize("limit", ["max_uses", "max_total_bytes"])
def test_spent_uses_keep_the_token_file_small(tmp_path, limit):
    """Many deliveries on one token leave a bounded record, and each still counts (§8)."""
    from peerdrop_py.peer import Store

    many = 1_000
    store = Store(tmp_path)
    record = {"grant": "push", "max_uses": None, "max_total_bytes": None} | {limit: many}
    store.append("tokens", "t", record)
    peer = Peer.__new__(Peer)  # its store alone, with no endpoint
    peer.store, peer._uses_held, peer._bytes_held = store, {}, {}
    item = [{"id": "a", "kind": "file", "size": 1}]

    def deliver(name):
        with peer._use("t", record, "p", name, item) as spend:
            spend()

    for i in range(many):
        deliver(f"d{i}")
    assert len(store.read("tokens", "t")) < 200
    deliver(f"d{many - 1}")  # the latest delivery may still go on for free
    with pytest.raises(Declined, match="token_used_up"):
        deliver("one more")


def test_modified_ms_omits_out_of_range_timestamps(tmp_path, monkeypatch):
    """Pre-1970 and > 2^53-1 timestamps are omitted from offers (§6.1), matching Rust."""
    from types import SimpleNamespace

    from peerdrop_py import peer
    from peerdrop_py.v2 import send as v2_send

    assert peer.modified_ms(SimpleNamespace(st_mtime_ns=-1_000_000)) is None
    assert peer.modified_ms(SimpleNamespace(st_mtime_ns=0)) == 0
    assert peer.modified_ms(SimpleNamespace(st_mtime_ns=rules.MAX_INT * 1_000_000)) == rules.MAX_INT
    assert peer.modified_ms(SimpleNamespace(st_mtime_ns=(rules.MAX_INT + 1) * 1_000_000)) is None

    sample = tmp_path / "archive.txt"
    sample.write_bytes(b"old")
    monkeypatch.setattr(peer, "modified_ms", lambda _stat: None)

    items, _ = peer.collect([sample])
    assert len(items) == 1
    assert items[0]["size"] == 3
    assert "modified_ms" not in items[0]

    v2_items, sources = v2_send.gather([sample], None, None)
    assert len(v2_items) == 1
    assert "modified_ms" not in v2_items[0]
    with sources[v2_items[0]["id"]]() as handle:
        assert handle.read() == b"old"


def test_a_file_from_before_1970_arrives(tmp_path):
    async def go():
        async with Pair(tmp_path) as p:
            old = tmp_path / "old.txt"
            old.write_bytes(b"old")
            os.utime(old, (0, -2_000))
            out = await p.b.push(p.a.issue("push", tmp_path / "in"), [old])
            assert statuses(out) == {"saved"} and (tmp_path / "in" / "old.txt").read_bytes() == b"old"

    run(go())


def test_a_clock_set_back_does_not_forget_the_newest_delivery(tmp_path):
    from peerdrop_py.peer import Store

    store = Store(tmp_path)
    ahead = time.time() + 3600
    for n in range(5):
        store.append("deliveries", ["early", n], {"n": n})
        os.utime(store.file("deliveries", ["early", n]), (ahead + n, ahead + n))
    store.append("deliveries", ["new"], {"n": "new"})
    store.prune("deliveries", 5)
    assert store.read("deliveries", ["new"]) == [{"n": "new"}]
    assert not store.read("deliveries", ["early", 0]), "of the early ones, the oldest goes"
    assert store.read("deliveries", ["early", 1])


def test_a_delivery_whose_file_time_is_rounded_up_is_still_new(tmp_path):
    from peerdrop_py.peer import Store

    store = Store(tmp_path)
    for name, off in [("old", -60), ("new", 1)]:
        store.append("deliveries", [name], {"n": name})
        at = time.time() + off
        os.utime(store.file("deliveries", [name]), (at, at))
    store.prune("deliveries", 1)
    assert store.read("deliveries", ["new"]) == [{"n": "new"}]
