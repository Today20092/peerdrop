"""The current push token and a human decision are separate, even for known devices."""

import asyncio
import io
from contextlib import asynccontextmanager
from dataclasses import replace

import pytest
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
    from peerdrop_py import rules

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
