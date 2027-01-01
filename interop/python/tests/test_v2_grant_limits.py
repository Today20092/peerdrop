"""The current push token and a human decision are separate, even for known devices."""

import asyncio
import errno
import io
import json
import os
import threading
from contextlib import asynccontextmanager
from dataclasses import replace
from types import SimpleNamespace
from weakref import WeakValueDictionary

import pytest
from peerdrop_py import peer, rules
from peerdrop_py.v2 import code
from peerdrop_py.v2.code import Lock
from peerdrop_py.v2.send import push
from test_peer import run
from test_v2_pair import Device


@asynccontextmanager
async def paired(tmp_path):
    host = await Device("receiver", tmp_path / "receiver").start()
    guest = await Device("sender", tmp_path / "sender").start()
    try:
        host.peer.trust.pin(guest.peer.id, [], "sender")
        yield host, guest
    finally:
        await guest.stop()
        await host.stop()


def invitation(host, **limits):
    # A dedicated folder, separate from the recipient's ordinary inbox.
    grant = host.peer.issue("push", host.home / "in" / "selected", **limits)
    return replace(grant, addrs=host.link.addrs)


def stored(host):
    # Include partial files in every token-specific destination, even before consent.
    return [path for path in (host.home / "in").rglob("*") if path.is_file()]


@pytest.mark.parametrize(
    "scope, refusal",
    [
        ("other-peer", "token_invalid"),
        ("expired", "token_expired"),
        ("other-peer-expired", "token_invalid"),
        ("too-large", "token_used_up"),
    ],
)
def test_no_paired_fallback_or_prompt_for_an_ineligible_grant(tmp_path, scope, refusal):
    async def go():
        async with paired(tmp_path) as (host, guest):
            limits = {
                "other-peer": {"peer": host.peer.id},
                "expired": {"expires_at": 1},
                "other-peer-expired": {"peer": host.peer.id, "expires_at": 1},
                "too-large": {"max_total_bytes": 4},
            }
            result = await push(guest.peer, invitation(host, **limits[scope]), text="first")
            assert result.get("declined") == refusal
            assert not host.asked and not stored(host)

    run(go())


@pytest.mark.parametrize("limit", [{"max_uses": 1}, {"max_total_bytes": 5}])
@pytest.mark.parametrize("accept", [False, True])
def test_hold_release_and_spend_the_last_allowance(tmp_path, limit, accept):
    async def go():
        async with paired(tmp_path) as (host, guest):
            grant = invitation(host, peer=guest.peer.id, **limit)
            waiting, decide = asyncio.Event(), asyncio.Event()

            async def prompt(offer):
                host.asked.append(offer)
                if len(host.asked) == 1:
                    waiting.set()
                    await decide.wait()
                    return accept
                return True

            host.peer.ask = prompt
            first = asyncio.create_task(push(guest.peer, grant, text="first", digests=True))
            try:
                await asyncio.wait_for(waiting.wait(), timeout=5)
                pending = await push(guest.peer, grant, text="other", digests=True)
                assert pending.get("declined") == "busy"
                assert len(host.asked) == 1 and not stored(host)
                decide.set()
                result = await first
            finally:
                decide.set()
                first.cancel()
                await asyncio.gather(first, return_exceptions=True)

            if not accept:
                assert result.get("declined") == "user_declined" and not stored(host)
                result = await push(guest.peer, grant, text="first", digests=True)
            assert result["items"][0]["status"] == "saved"
            prompts = 1 if accept else 2
            assert len(host.asked) == prompts
            delivery = result["delivery_id"]
            await host.stop()
            await host.start()
            after = replace(grant, addrs=host.link.addrs)
            same = await push(guest.peer, after, text="first", delivery=delivery, digests=True)
            assert same["items"][0]["status"] == "saved"
            changed = await push(guest.peer, after, text="other", delivery=delivery, digests=True)
            assert changed.get("declined") == "delivery_conflict"
            changed_target = host.peer.issue("push", host.home / "in" / "elsewhere", peer=guest.peer.id)
            other = replace(changed_target, addrs=host.link.addrs)
            conflict = await push(guest.peer, other, text="first", delivery=delivery, digests=True)
            assert conflict.get("declined") == "delivery_conflict"
            new = await push(guest.peer, after, text="other", digests=True)
            assert new.get("declined") == "token_used_up"
            assert len(host.asked) == prompts
            expected = host.home / "in" / "selected" / "message.txt"
            assert stored(host) == [expected] and expected.read_bytes() == b"first"

    run(go())


def test_only_selected_items_spend_the_byte_budget(tmp_path):
    async def go():
        async with paired(tmp_path) as (host, guest):
            grant = invitation(host, peer=guest.peer.id, max_total_bytes=5)
            left, right = tmp_path / "left", tmp_path / "right"
            left.write_bytes(b"ab")
            right.write_bytes(b"cde")

            async def choose(offer):
                host.asked.append(offer)
                return {i["id"] for i in offer["items"] if i["path"] == "left"}

            host.peer.ask = choose
            offered = await push(guest.peer, grant, paths=[left, right], digests=True)
            assert {i["path"]: i["status"] for i in offered["items"]} == {"left": "saved", "right": "skipped"}
            folder = host.home / "in" / "selected"
            assert stored(host) == [folder / "left"]
            await host.stop()
            await host.start()
            after = replace(grant, addrs=host.link.addrs)
            too_much = await push(guest.peer, after, text="four")
            assert too_much.get("declined") == "token_used_up" and len(host.asked) == 1
            fits = await push(guest.peer, after, paths=[right], digests=True)
            assert fits["items"][0]["status"] == "saved" and len(host.asked) == 2
            extra = await push(guest.peer, after, text="x")
            assert extra.get("declined") == "token_used_up" and len(host.asked) == 2
            assert {p: p.read_bytes() for p in stored(host)} == {folder / "left": b"ab", folder / "right": b"cde"}

    run(go())


def test_a_pipe_holds_the_last_byte_while_the_person_decides(tmp_path):
    async def go():
        async with paired(tmp_path) as (host, guest):
            grant = invitation(host, max_total_bytes=1)
            pending = []

            async def prompt(offer):
                if offer["items"][0]["id"] == "pipe":
                    pending.append(await push(guest.peer, grant, text="x"))
                return True

            host.peer.ask = prompt
            result = await push(guest.peer, grant, pipe=("log", io.BytesIO(b"y")))
            assert pending[0].get("declined") == "busy"
            assert result["items"][0]["status"] == "saved"

    run(go())


def test_folding_uses_does_not_charge_a_running_pipe_twice(tmp_path, monkeypatch):
    async def go():
        async with paired(tmp_path) as (host, guest):
            grant = invitation(host, max_total_bytes=2)
            sync, other = peer.to_disk, []

            async def meanwhile(save, *partials):
                if partials[0].suffix == ".pipe":
                    other.append(await push(guest.peer, grant, text=""))
                await sync(save, *partials)

            monkeypatch.setattr(peer, "KEPT_USES", 1)
            monkeypatch.setattr(peer, "to_disk", meanwhile)
            result = await push(guest.peer, grant, pipe=("log", io.BytesIO(b"x")))
            assert result["items"][0]["status"] == other[0]["items"][0]["status"] == "saved"
            assert (await push(guest.peer, grant, text="y"))["items"][0]["status"] == "saved"

    run(go())


def test_a_revoked_token_cannot_start_an_unlimited_pipe(tmp_path, monkeypatch):
    async def go():
        async with paired(tmp_path) as (host, guest):
            grant = invitation(host, max_total_bytes=1)
            token = rules.token_id(rules.token_secret(grant.token))
            prepare, writes = peer.partials_in, []

            def revoke(root):
                host.peer.revoke(token)
                return prepare(root)

            monkeypatch.setattr(peer, "partials_in", revoke)
            monkeypatch.setattr(rules, "write_all", lambda file, data: writes.append(data))
            await push(guest.peer, grant, pipe=("log", io.BytesIO(b"xx")))
            assert not host.peer.store.file("tokens", token).exists()
            assert not writes and not stored(host)

    run(go())


def test_a_pipe_spends_the_byte_budget_as_it_arrives(tmp_path):
    """An unknown length needs one byte to start, and counts what came (v2 §8.4)."""

    async def go():
        async with paired(tmp_path) as (host, guest):
            grant = invitation(host, peer=guest.peer.id, max_total_bytes=10)

            async def pipe(data):
                result = await push(guest.peer, grant, pipe=("log", io.BytesIO(data)))
                end = result["items"][0]
                return result.get("declined") or end.get("reason") or end["status"]

            assert await pipe(b"1234") == "saved"
            # What was booked ahead came back: six bytes are left, and seven are one too many.
            assert await pipe(b"1234567") == "too_large"
            assert await pipe(b"123456") == "saved"
            assert await pipe(b"1") == "token_used_up"
            assert sorted(f.read_bytes() for f in stored(host)) == [b"1234", b"123456"]

    run(go())


def test_bytes_of_a_pipe_are_counted_before_they_are_kept(tmp_path, monkeypatch):
    """After a crash the token has never counted too little (v2 §8.4)."""

    async def go():
        async with paired(tmp_path) as (host, guest):
            grant = invitation(host, peer=guest.peer.id, max_total_bytes=10)
            counted, real = [], rules.write_all
            token = rules.token_id(rules.token_secret(grant.token))

            def write_all(file, data):
                _, uses = host.peer._spent(token)
                counted.append(sum(sum(paid.values()) for paid in uses.values()))
                real(file, data)

            monkeypatch.setattr(rules, "write_all", write_all)
            await push(guest.peer, grant, pipe=("log", io.BytesIO(b"1234")))
            assert counted and min(counted) >= 4

    run(go())


def elsewhere(store, token, monkeypatch, write):
    """Another process revokes `token` once this one is about to `write`. It may have to wait.
    Gives what waits for its end."""
    other = peer.Store(store.home)
    other.lock = Lock(store.home)  # its own, as in another process
    there = SimpleNamespace(store=other, _stop=lambda _: asyncio.Event())
    revoking = threading.Thread(target=peer.Peer.revoke, args=(there, token))
    real = getattr(store, write)

    def slow(kind, *args):
        if kind == "tokens" and revoking.ident is None:
            revoking.start()
            revoking.join(0.3)
        real(kind, *args)

    monkeypatch.setattr(store, write, slow)

    def done():
        assert revoking.ident, f"nothing was written with {write}"
        revoking.join()

    return done


@pytest.mark.parametrize(
    "limits, write", [({"max_uses": 9}, "append"), ({"max_uses": 9}, "rewrite"), ({"first_peer": True}, "append")]
)
def test_a_token_that_another_process_revokes_stays_revoked(tmp_path, monkeypatch, limits, write):
    async def go():
        async with paired(tmp_path) as (host, guest):
            monkeypatch.setattr(peer, "KEPT_USES", 0)  # so that one use rewrites the file
            store = host.peer.store
            grant, other = invitation(host, **limits), invitation(host, max_uses=8)
            token = rules.token_id(rules.token_secret(grant.token))
            done = elsewhere(store, token, monkeypatch, write)
            await push(guest.peer, grant, text="first")
            done()
            assert not store.file("tokens", token).exists()
            assert (await push(guest.peer, grant, text="second")).get("declined") == "token_invalid"
            store.append("tokens", "left by an older version", {"use": ["p", "d"], "sizes": {}})
            result = await push(guest.peer, other, text="third")
            assert [item["status"] for item in result["items"]] == ["saved"]

    run(go())


def test_bytes_counted_on_arrival_do_not_bring_a_revoked_token_back(tmp_path, monkeypatch):
    store = peer.Store(tmp_path)
    store.append("tokens", "t", {"max_total_bytes": 9})
    one = peer.Peer.__new__(peer.Peer)  # its store alone, with no endpoint
    one.store, one._uses_held, one._bytes_held = store, {}, {}
    done = elsewhere(store, "t", monkeypatch, "append")
    with one._counting("t", "p", "d", "a") as count:
        count(1)
        done()
        with pytest.raises(rules.ItemFailed, match="not_saved"):
            count(9)
    assert not store.file("tokens", "t").exists()


def test_nothing_is_counted_while_another_program_keeps_the_lock(tmp_path, monkeypatch):
    async def go():
        async with paired(tmp_path) as (host, guest):
            grant = invitation(host, max_uses=9)
            store = host.peer.store
            before = store.all("tokens")
            monkeypatch.setattr(code, "PATIENCE", 0.05)
            with Lock(store.home):  # of another process
                result = await push(guest.peer, grant, text="first")
                with pytest.raises(PermissionError if os.name == "nt" else BlockingIOError):
                    host.peer.revoke(rules.token_id(rules.token_secret(grant.token)))
            assert [item["status"] for item in result["items"]] == ["not_delivered"]
            assert store.all("tokens") == before and not stored(host)
            # It may still be given back, but not to what ran when the person ended it.
            assert host.peer._stop(rules.token_id(rules.token_secret(grant.token))).is_set()
            result = await push(guest.peer, invitation(host, max_uses=8), text="second")
            assert [item["status"] for item in result["items"]] == ["saved"]

    run(go())


def test_what_needs_no_count_works_while_another_program_keeps_the_lock(tmp_path, monkeypatch):
    async def go():
        async with paired(tmp_path) as (host, guest):
            free, first = invitation(host), invitation(host, first_peer=True)
            (file := tmp_path / "a.txt").write_text("text")
            monkeypatch.setattr(code, "PATIENCE", 0.05)
            with Lock(host.peer.store.home):
                assert await ends(guest, first, text="no") == ["not_delivered"]
                assert await ends(guest, free, text="yes") == ["saved"]
                assert await ends(guest, host.link, [file]) == ["saved"]

    run(go())


def test_a_lock_io_error_stops_a_spend(tmp_path, monkeypatch):
    def broken(_):
        raise OSError(errno.EIO, "lock failed")

    one = peer.Peer.__new__(peer.Peer)
    one.store, one._uses_held, one._bytes_held = peer.Store(tmp_path), {}, {}
    record = {"max_uses": 1}
    one.store.append("tokens", "t", record)
    with one._use("t", record, "p", "d") as spend:
        with monkeypatch.context() as failing:
            failing.setattr(code, "_try_lock", broken)
            with pytest.raises(OSError, match="lock failed"):
                spend()
    assert one.store.read("tokens", "t") == [record]


@pytest.mark.parametrize("windows", [False, True])
def test_everything_works_on_a_drive_without_locks(tmp_path, monkeypatch, windows):
    def none(_):
        raise OSError(errno.ENOLCK, "no locks here")

    async def go():
        async with paired(tmp_path) as (host, guest):
            grants = [invitation(host, **limits) for limits in ({}, {"max_uses": 1}, {"first_peer": True})]
            (file := tmp_path / "a.txt").write_text("text")
            monkeypatch.setattr(code, "_try_lock", none)
            monkeypatch.setattr(code, "OPEN_FILES_STAY", windows)
            assert await ends(guest, host.link, [file]) == ["saved"]
            for grant in grants:
                assert await ends(guest, grant, text="yes") == ["saved"]
            assert (await push(guest.peer, grants[1], text="no")).get("declined") == "token_used_up"
            for grant in grants:
                host.peer.revoke(rules.token_id(rules.token_secret(grant.token)))
                assert (await push(guest.peer, grant, text="no")).get("declined") == "token_invalid"
            assert not host.peer.store.all("tokens")

    run(go())


async def ends(guest, *args, **kwargs):
    return [item["status"] for item in (await push(guest.peer, *args, **kwargs))["items"]]


def test_a_line_that_is_half_written_is_not_read_yet(tmp_path):
    store = peer.Store(tmp_path)
    store.append("tokens", "t", {"token": "x"})
    whole = json.dumps({"use": ["p", "d"], "sizes": {"a": 12}})
    file = store.file("tokens", "t")
    before = file.read_text("utf-8")
    for end in range(len(whole)):
        file.write_text(before + "\n" + whole[:end], "utf-8")
        assert store.read("tokens", "t") == [{"token": "x"}]


def head(*marks, place="none", **more):
    return {"place": place, "items": {str(n): [mark, None] for n, mark in enumerate(marks)}} | more


@pytest.mark.parametrize("limit", [{"max_uses": 1}, {"max_total_bytes": 5}])
def test_two_processes_cannot_spend_the_last_allowance_twice(tmp_path, limit):
    record = {"max_uses": None} | limit
    items = [{"kind": "file", "id": "a", "size": 5}]
    one, two = peer.Peer.__new__(peer.Peer), peer.Peer.__new__(peer.Peer)
    for owner in (one, two):
        owner.store, owner._uses_held, owner._bytes_held = peer.Store(tmp_path), {}, {}
    one.store.append("tokens", "t", record)
    with one._use("t", record, "p", "first", items) as first:
        with two._use("t", record, "p", "second", items) as second:
            first()
            with pytest.raises(rules.Declined, match="token_used_up"):
                second()
    assert one._spent("t")[1].keys() == {("p", "first")}


@pytest.mark.parametrize("when", ["while the person thinks", "just before the write"])
def test_a_delivery_that_another_process_took_is_busy(tmp_path, monkeypatch, when):
    async def go():
        async with paired(tmp_path) as (host, guest):
            file, delivery = tmp_path / "a.txt", "0" * 32
            file.write_text("text")
            store, key = host.peer.store, [guest.peer.id, delivery]
            takes, remember = [lambda: store.append("deliveries", key, head("other"))], host.peer._remember

            async def ask(_):
                if when == "while the person thinks":
                    takes.pop()()
                return True

            def late(*args, **kwargs):
                if takes:
                    takes.pop()()
                remember(*args, **kwargs)

            host.peer.ask = ask
            monkeypatch.setattr(host.peer, "_remember", late)
            assert (await push(guest.peer, host.link, [file], delivery=delivery)).get("declined") == "busy"
            assert store.read("deliveries", key) == [head("other")] and not stored(host)

    run(go())


@pytest.mark.parametrize(
    "second, saved",
    [
        (head("a", "b"), {"0", "1"}),  # the usual case: one sender, the same offer
        (head("a", "other"), {"0"}),  # which of the two was saved is not known
        (head("a", "b", place="elsewhere"), set()),
    ],
)
def test_a_record_that_two_processes_began_can_be_read(tmp_path, second, saved):
    one = peer.Peer.__new__(peer.Peer)  # its store alone, with no endpoint
    one.store = store = peer.Store(tmp_path)
    lines = [{"id": id, "status": "saved"} for id in "012"]
    for line in (lines[0], head("a", "b"), second, *lines):
        store.append("deliveries", ["p", "d"], line)
    known, results = one._remembered("p", "d")
    assert results.keys() == saved
    assert known.pop("unclear", set()) == {"0", "1"} - saved
    assert known == head("a", "b", by="person")


@pytest.mark.parametrize("other", ["a", "b"])
def test_only_one_goes_on_if_the_other_is_slow_to_write(tmp_path, monkeypatch, other):
    """One process makes the file and is held up. The next one takes that for what a crash left."""
    slow, fast = peer.Peer.__new__(peer.Peer), peer.Peer.__new__(peer.Peer)
    for one in slow, fast:
        one.store, one._locks = peer.Store(tmp_path), WeakValueDictionary()
    append = slow.store.append

    def late(*args):
        fast._remember("p", "d", "none", head(other)["items"])
        append(*args)

    monkeypatch.setattr(slow.store, "append", late)
    with pytest.raises(rules.Declined, match="busy"):
        slow._remember("p", "d", "none", head("a")["items"])
    fast.store.append("deliveries", ["p", "d"], {"id": "0", "status": "saved"})
    known, results = fast._remembered("p", "d")
    assert known.get("unclear", set()) == (set() if other == "a" else {"0"})
    assert results.keys() == {"0"} - known.get("unclear", set())


@pytest.mark.parametrize("by", [(None, None), (None, "grant"), ("grant", None), ("grant", "grant")])
def test_no_grant_finishes_what_one_of_two_processes_asked_a_person(tmp_path, by):
    one = peer.Peer.__new__(peer.Peer)
    one.store = peer.Store(tmp_path)
    for who in by:
        one.store.append("deliveries", ["p", "d"], head("a", **({"by": who} if who else {})))
    known, _ = one._remembered("p", "d")
    assert known.get("by", "person") == ("grant" if None not in by else "person")


@pytest.mark.parametrize(
    "left", ["", "\n", "\n" + json.dumps(head("old"))[:20], '\n{"id": "1", "status": "saved"}'],
    ids=["empty", "line break", "half a line", "only a result"],
)  # fmt: skip
def test_a_delivery_whose_first_line_a_crash_cut_short_can_be_taken(tmp_path, left):
    async def go():
        async with paired(tmp_path) as (host, guest):
            delivery, store = "0" * 32, host.peer.store
            (file := tmp_path / "a.txt").write_text("text")
            record = store.file("deliveries", [guest.peer.id, delivery])
            record.parent.mkdir(exist_ok=True)
            record.write_text(left, "utf-8")
            assert host.peer._delivery_status(guest.peer.id, delivery)["state"] == "unknown"
            for _ in range(2):  # the second time it is known, and nothing comes again
                assert await ends(guest, host.link, [file], delivery=delivery) == ["saved"]
            assert len(stored(host)) == 1

    run(go())


def test_a_retry_resolves_an_ambiguous_item_once(tmp_path):
    async def go():
        async with paired(tmp_path) as (host, guest):
            delivery = "0" * 32
            key = [guest.peer.id, delivery]
            item = {"id": "text", "kind": "file", "path": "message.txt", "size": 5}
            for mark in (rules.item_digest(item), "other"):
                host.peer.store.append("deliveries", key, {"place": "none", "items": {"text": [mark, None]}})
            host.peer.store.append("deliveries", key, {"id": "text", "status": "saved"})
            before = host.peer.store.read("deliveries", key)
            changed = await push(guest.peer, host.link, text="changed", delivery=delivery)
            assert changed.get("declined") == "delivery_conflict"
            assert host.peer.store.read("deliveries", key) == before
            for _ in range(2):
                result = await push(guest.peer, host.link, text="first", delivery=delivery, digests=True)
                assert result["items"][0]["status"] == "saved"
            assert len(host.asked) == len(stored(host)) == 1

    run(go())
