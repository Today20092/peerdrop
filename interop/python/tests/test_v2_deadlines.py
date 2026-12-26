"""§3.4. Drive the two watchdogs with the same counters the sender and receiver use."""

import asyncio
from types import SimpleNamespace

import pytest
from peerdrop_py.v2 import frames, session
from peerdrop_py.v2.pause import Board, Told


def expires(monkeypatch, *, sender=False, moves=(), progress=(), hashing=False):
    now = 0
    board, told = Board("transfer"), Told({"one": 2000})

    async def tick(seconds):
        nonlocal now
        assert seconds == 1 and now < 2000, "watchdog failed to expire"
        now += 1
        if now in moves:
            board.moved("one", now)
        if now in progress:
            told.hear({"items": [{"id": "one", "phase": "transferring", "bytes_done": now}]})

    def items():
        return 0, board.changes

    def patience():
        return frames.HASHING if hashing and not told.total else frames.DATA

    # Never replace asyncio.sleep or time.monotonic on the event loop's own modules.
    with monkeypatch.context() as local:
        local.setattr(session, "time", SimpleNamespace(monotonic=lambda: now))
        local.setattr(session, "asyncio", SimpleNamespace(sleep=tick))
        if sender:
            asyncio.run(session.stands_still(items, lambda: frames.NO_CHANGE))
        else:
            asyncio.run(session.stalled(items, lambda: told.total, patience))
    return now


@pytest.mark.parametrize("sender, silence", [(False, 60), (True, 600)])
def test_one_slow_item_stays_live_then_stalls(monkeypatch, sender, silence):
    moves = range(59, 709, 59)
    assert moves[-1] > 600
    assert expires(monkeypatch, sender=sender, moves=moves) == moves[-1] + silence
    assert expires(monkeypatch, sender=sender) == silence


@pytest.mark.parametrize("sender", [False, True])
def test_increasing_remote_progress_never_resets_the_item_deadline(monkeypatch, sender):
    assert expires(monkeypatch, sender=sender, progress=range(1, 1000)) == 600
    assert expires(monkeypatch, sender=sender, moves=[599], progress=range(1, 1500)) == 1199


def test_receiver_deadlines_are_separate(monkeypatch):
    assert expires(monkeypatch, progress=[59]) == 119
    assert expires(monkeypatch, hashing=True) == 300
    assert expires(monkeypatch, hashing=True, progress=[299]) == 359
    assert expires(monkeypatch, moves=[59], progress=[118]) == 178
