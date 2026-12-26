"""Recognition, consent and a separate grant survive or end independently (§9.1, §11.3)."""

import asyncio
from dataclasses import replace

import pytest
from peerdrop_py import rules
from peerdrop_py.v2 import frames
from peerdrop_py.v2.send import push
from test_peer import run
from test_v2_pair import Device


@pytest.mark.parametrize("decision, outcome", [(False, "user_declined"), (None, "no_answer"), (True, "saved")])
def test_recognition_still_needs_an_answer(tmp_path, monkeypatch, decision, outcome):
    async def go():
        host, guest = [await Device(n, tmp_path / n).start() for n in ("host", "guest")]
        waiting, release = asyncio.Event(), asyncio.Event()

        async def prompt(offer):
            waiting.set()
            await release.wait()
            return decision

        host.peer.trust.pin(guest.peer.id, [], "guest")
        host.peer.ask = prompt
        if decision is None:
            monkeypatch.setattr(frames, "ANSWER", 0.05)
        sending = asyncio.create_task(push(guest.peer, host.link, text="example"))
        try:
            await asyncio.wait_for(waiting.wait(), 5)
            assert not host.files() and not host.partial()
            if decision is not None:
                release.set()
            result = await asyncio.wait_for(sending, 5)
            assert (result.get("declined") or result["items"][0]["status"]) == outcome
            assert [p.read_bytes() for p in host.files()] == ([b"example"] if decision else [])
            assert not host.partial()
        finally:
            release.set()
            sending.cancel()
            await asyncio.gather(sending, return_exceptions=True)
            await host.stop()
            await guest.stop()

    run(go())


def test_removed_pairing_and_separate_grant_across_restarts(tmp_path):
    async def go():
        host, guest = [await Device(n, tmp_path / n).start() for n in ("host", "guest")]
        try:
            identity = guest.peer.id
            host.peer.trust.pin(identity, [], "guest")
            target = host.home / "in" / "granted"
            grant = host.peer.issue("push", target)
            assert host.peer.trust.unpair(identity)
            await host.stop()
            await host.start()
            assert identity not in host.trusts()
            assert (await push(guest.peer, host.link, text="refused"))["declined"] == "unauthorized"
            assert not host.asked and not host.files()

            # Only the address is refreshed. Retain the original separate grant.
            granted = replace(grant, addrs=host.link.addrs)
            result = await push(guest.peer, granted, text="allowed")
            assert result["items"][0]["status"] == "saved"
            assert len(host.asked) == 1  # this application's grant still asks
            assert host.files() == [target / "message.txt"]
            host.peer.revoke(rules.token_id(rules.token_secret(grant.token)))
            await host.stop()
            await host.start()
            after = replace(grant, addrs=host.link.addrs)
            assert (await push(guest.peer, after, text="revoked"))["declined"] == "token_invalid"
            assert len(host.asked) == 1 and [p.read_bytes() for p in host.files()] == [b"allowed"]
        finally:
            await host.stop()
            await guest.stop()

    run(go())
