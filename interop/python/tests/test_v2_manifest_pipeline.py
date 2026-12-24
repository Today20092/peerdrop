"""Pipelined paged manifests (§6.5): page 0 stays stop-and-wait, pages 1..N pipeline with a bounded
window, crossing declines are handled cleanly, and live transfers work end-to-end."""

import asyncio
from types import SimpleNamespace

import pytest
from peerdrop_py.rules import Declined, Malformed
from peerdrop_py.v2 import frames, hello, manifest, send
from peerdrop_py.v2.manifest import Paged
from peerdrop_py.v2.negotiated import Negotiated
from peerdrop_py.v2.pause import Stops
from peerdrop_py.v2.session import Control
from test_peer import run
from test_v2_receipt import Devices


class FakeControl:
    """In-memory control stream recording the exact interleaving of sent offers and received acks."""

    def __init__(self):
        self.sent: list[dict] = []
        self.inbox: asyncio.Queue[dict] = asyncio.Queue()
        self.sent_event = asyncio.Event()
        self.writing = False

    async def say(self, message: dict):
        self.sent.append(message)
        self.sent_event.set()
        await asyncio.sleep(0)

    async def hear(self, within=None) -> dict:
        return await self.inbox.get()

    def push(self, message: dict):
        self.inbox.put_nowait(message)


def make_sending(n_items: int, per_page: int = 1) -> tuple[send.Sending, FakeControl]:
    items = [{"id": f"{i:04}", "kind": "file", "path": f"f{i}.txt", "size": 1} for i in range(n_items)]
    offer = {"type": "offer", "transfer_id": "t1", "delivery_id": "d1", "items": items}
    peer = SimpleNamespace(_wishes=Stops)
    sending = send.Sending(peer, offer, {}, retry=False)
    limits = hello.OURS | {"max_items_per_page": per_page}
    sending.pages = Paged(offer, limits)
    control = FakeControl()
    sending.control = control  # ty: ignore[invalid-assignment]
    return sending, control


def test_page_0_waits_then_later_pages_pipeline_within_window(monkeypatch):
    """Page 0 MUST wait for its ack; pages 1..N pipeline up to `PIPELINE_WINDOW` in flight."""
    monkeypatch.setattr(manifest, "PIPELINE_WINDOW", 4)

    async def go():
        sending, control = make_sending(10, per_page=1)
        task = asyncio.create_task(sending._propose())

        # Only page 0 may be sent before page 0 is acknowledged.
        await asyncio.sleep(0.02)
        assert [m["page_index"] for m in control.sent] == [0]

        # Ack page 0 -> sender pipelines pages 1..4 (window = 4) without waiting for ack 1.
        control.push({"type": "manifest_ack", "transfer_id": "t1", "page_index": 0, "next_item": 1})
        for _ in range(20):
            if len(control.sent) >= 5:
                break
            await asyncio.sleep(0.005)
        assert [m["page_index"] for m in control.sent] == [0, 1, 2, 3, 4]
        assert not task.done()

        # Ack pages 1 and 2 -> window slides to allow pages 5 and 6.
        control.push({"type": "manifest_ack", "transfer_id": "t1", "page_index": 1, "next_item": 2})
        control.push({"type": "manifest_ack", "transfer_id": "t1", "page_index": 2, "next_item": 3})
        for _ in range(20):
            if len(control.sent) >= 7:
                break
            await asyncio.sleep(0.005)
        assert [m["page_index"] for m in control.sent] == [0, 1, 2, 3, 4, 5, 6]

        # Ack remaining pages 3..9 as each page is sent.
        for idx in range(3, 10):
            while len(control.sent) <= idx:
                await asyncio.sleep(0.002)
            control.push({"type": "manifest_ack", "transfer_id": "t1", "page_index": idx, "next_item": idx + 1})
        await asyncio.wait_for(task, timeout=2)
        assert [m["page_index"] for m in control.sent] == list(range(10))

    run(go())


def test_page_0_resume_jump_skips_held_pages_and_pipelines_rest(monkeypatch):
    """Manifest resume on page 0 skips held pages and pipelines only the remaining pages."""
    monkeypatch.setattr(manifest, "PIPELINE_WINDOW", 4)

    async def go():
        sending, control = make_sending(8, per_page=1)
        task = asyncio.create_task(sending._propose())
        await asyncio.sleep(0.01)
        assert [m["page_index"] for m in control.sent] == [0]

        # Receiver already holds items 0..4 (next_item=5) -> sender skips pages 1..4.
        control.push({"type": "manifest_ack", "transfer_id": "t1", "page_index": 0, "next_item": 5})
        for _ in range(20):
            if len(control.sent) >= 4:
                break
            await asyncio.sleep(0.005)
        assert [m["page_index"] for m in control.sent] == [0, 5, 6, 7]

        for idx in (5, 6, 7):
            control.push({"type": "manifest_ack", "transfer_id": "t1", "page_index": idx, "next_item": idx + 1})
        await asyncio.wait_for(task, timeout=2)

    run(go())


def test_decline_mid_pipeline_stops_sending(monkeypatch):
    """A `decline` while pages are in flight stops sending further pages and raises `Declined`."""
    monkeypatch.setattr(manifest, "PIPELINE_WINDOW", 4)

    async def go():
        sending, control = make_sending(20, per_page=1)
        task = asyncio.create_task(sending._propose())
        await asyncio.sleep(0.01)
        control.push({"type": "manifest_ack", "transfer_id": "t1", "page_index": 0, "next_item": 1})
        for _ in range(20):
            if len(control.sent) >= 5:
                break
            await asyncio.sleep(0.005)
        control.push({"type": "decline", "transfer_id": "t1", "reason": "manifest_invalid"})
        with pytest.raises(Declined) as exc:
            await asyncio.wait_for(task, timeout=2)
        assert exc.value.reason == "manifest_invalid"
        assert len(control.sent) <= 5

    run(go())


@pytest.mark.parametrize(
    "bad_ack",
    [
        {"type": "manifest_ack", "transfer_id": "t1", "page_index": 2, "next_item": 3},  # out of order
        {"type": "manifest_ack", "transfer_id": "t1", "page_index": 1, "next_item": 3},  # later page jumped
    ],
)
def test_bad_pipelined_ack_raises_malformed(monkeypatch, bad_ack):
    monkeypatch.setattr(manifest, "PIPELINE_WINDOW", 4)

    async def go():
        sending, control = make_sending(6, per_page=1)
        task = asyncio.create_task(sending._propose())
        await asyncio.sleep(0.01)
        control.push({"type": "manifest_ack", "transfer_id": "t1", "page_index": 0, "next_item": 1})
        control.push(bad_ack)
        with pytest.raises(Malformed):
            await asyncio.wait_for(task, timeout=2)

    run(go())


def test_live_pipelined_manifest_and_crossing_decline(tmp_path, monkeypatch):
    """End-to-end over iroh: 12-page pipelined manifest succeeds, and a receiver on a single
    session ignores crossing pipelined pages after declining a bad page."""

    async def go():
        async with Devices(tmp_path) as d:
            names = [f"f{i:02}.txt" for i in range(12)]
            for name in names:
                (tmp_path / "src" / name).write_text(name)
            monkeypatch.setitem(hello.OURS, "max_items_per_page", 1)
            got = await d.push(*names)
            assert got == {name: "saved" for name in names}
            for name in names:
                assert (tmp_path / "in" / name).read_text() == name

            # Now test a raw single-transfer session where pages 1..3 are pipelined and page 1 is
            # invalid, so pages 2..3 cross the receiver's `decline` on control stream 0.
            conn = await d.b._connect(d.link, frames.ALPN)
            control = Control(await conn.open_bi())
            try:
                ours = hello.ours()
                ours["capabilities"] = ["paged_manifest"]
                await control.say(ours)
                theirs = await control.hear(frames.FIRST_MESSAGE)
                assert theirs["type"] == "hello"
                control.greeted(Negotiated(d.a.id, ours, theirs))

                items = [{"id": f"{i:02}", "kind": "file", "path": f"p{i}.txt", "size": 1} for i in range(4)]
                pages = Paged({"type": "offer", "transfer_id": "t-pipe", "items": list(items)}, hello.OURS).messages
                # Corrupt page 1's item id so page 1 triggers `manifest_invalid`, while pages 2..3
                # are already pipelined onto stream 0 behind it.
                bad_page1 = {**pages[1], "items": [{"id": "00", "kind": "file", "path": "p1.txt", "size": 1}]}

                await control.say(pages[0])
                ack0 = await control.hear(frames.FIRST_MESSAGE)
                assert ack0 == {"type": "manifest_ack", "transfer_id": "t-pipe", "page_index": 0, "next_item": 1}

                # Pipeline bad page 1 + crossing pages 2 and 3 without waiting for acks.
                await control.say(bad_page1)
                await control.say(pages[2])
                await control.say(pages[3])

                dec = await control.hear(frames.FIRST_MESSAGE)
                assert dec == {"type": "decline", "transfer_id": "t-pipe", "reason": "manifest_invalid"}

                # Session stays alive: a new valid offer on stream 0 still succeeds!
                await control.say(
                    {
                        "type": "offer",
                        "transfer_id": "t-after",
                        "items": [{"id": "1", "kind": "file", "path": "after.txt", "size": 0}],
                    }
                )
                acc = await control.hear(frames.FIRST_MESSAGE)
                assert acc["type"] == "accept" and acc["transfer_id"] == "t-after"
            finally:
                control.drop()
                conn.close(frames.DONE, b"")

    run(go())
