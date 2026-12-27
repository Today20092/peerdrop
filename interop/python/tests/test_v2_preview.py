"""Previews of a share that is fetched (§11.5): the vectors of preview-v2.json, and two peers."""

import asyncio
import io
import json
import struct
import zlib

import pytest
from peerdrop_py.rules import Malformed
from peerdrop_py.v2 import messages, preview
from peerdrop_py.v2.pull import fetch
from test_fixtures import FOLDER, cases
from test_peer import Pair, run, tree

PREVIEW = json.loads((FOLDER / "preview-v2.json").read_text("utf-8"))


def picture_of(case) -> bytes:
    data = bytes.fromhex(case["hex"])
    return data + bytes(case.get("pad_to", len(data)) - len(data))


@cases(PREVIEW["pictures"])
def test_pictures(case):
    try:
        got = preview.check(picture_of(case))
    except preview.Refused as e:
        got = {"reason": e.reason}
    assert got == case["expected"]


@cases(PREVIEW["messages"]["valid"])
def test_valid_messages(case):
    message = messages.decode(json.dumps(case["message"]).encode(), messages.frames.FrameLimits(2**21, 2**21))
    assert messages.needs(message) == ["x-preview"]


@cases(PREVIEW["messages"]["malformed"])
def test_malformed_messages(case):
    with pytest.raises(Malformed):
        messages.decode(json.dumps(case["message"]).encode(), messages.frames.FrameLimits(2**21, 2**21))


def test_the_caps_are_those_of_the_vectors():
    caps = (preview.MAX_BYTES, preview.MAX_SIDE, preview.MAX_PIXELS, preview.MAX_ITEMS)
    assert caps == tuple(PREVIEW[k] for k in ("max_bytes", "max_side", "max_pixels", "max_items"))


def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


def png(width, height, *more):
    ihdr = chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 0, 0, 0, 0))
    return preview.PNG + ihdr + b"".join(more) + chunk(b"IDAT", b"") + chunk(b"IEND", b"")


def answers(budget, opener=lambda: io.BytesIO(png(2, 2)), size=57):
    return asyncio.run(budget.answer("t", "1", opener, size)).get("reason")


def test_previews_are_refused_beyond_two_at_once_and_a_session_gets_so_many():
    busy = asyncio.Semaphore(0)
    assert answers(preview.Budget(busy)) == "busy"
    budget = preview.Budget(asyncio.Semaphore(preview.AT_ONCE))
    assert [answers(budget) for _ in range(preview.PER_SESSION)] == [None] * preview.PER_SESSION
    assert answers(budget) == "busy"
    assert answers(budget, None) == "unauthorized", "an item of no offer is no file to it"


def test_every_read_counts_whatever_it_shows():
    budget = preview.Budget(asyncio.Semaphore(preview.AT_ONCE))
    gif = lambda: io.BytesIO(b"GIF89a")  # noqa: E731
    assert [answers(budget, gif, 6) for _ in range(preview.PER_SESSION)] == ["unsupported"] * preview.PER_SESSION
    assert answers(budget) == "busy"


def test_an_item_without_a_size_is_not_read():
    def stream():
        raise AssertionError("a stream can be read only once")

    assert answers(preview.Budget(asyncio.Semaphore(preview.AT_ONCE)), stream, None) == "unsupported"


def test_a_preview_that_is_not_what_it_says_is_dropped():
    sent = preview.answer_of("t", "1", {"format": "png", "width": 2, "height": 2}, png(2, 2))
    shown = preview.shown(sent)
    assert isinstance(shown, tuple) and shown[0]["width"] == 2
    assert preview.shown(sent | {"width": 3}) == "internal"


def test_a_receiver_sees_previews_and_takes_only_what_it_chose(tmp_path):
    album = tmp_path / "album"
    album.mkdir()
    pictures = {
        "cat.png": png(2, 2),
        "bomb.png": png(100_000, 100_000),  # a pixel bomb of a few bytes
        "moving.png": png(8, 8, chunk(b"acTL", struct.pack(">II", 2, 0))),
        "a.svg": b"<svg xmlns='http://www.w3.org/2000/svg'/>",
        "page.html": b"<!DOCTYPE html><script>1</script>",
        "big.png": png(2, 2) + bytes(50_000),
        "note.txt": b"note",
    }
    for name, content in pictures.items():
        (album / name).write_bytes(content)
    seen = {}

    async def choose(offer):
        by_id = {i["id"]: i["path"] for i in offer["items"]}
        for id, shown in offer["previews"]:
            seen[by_id.get(id, id)] = shown if isinstance(shown, str) else shown[0]
        return {i["id"] for i in offer["items"] if i["path"] in ("album/cat.png", "album/note.txt")}

    async def go():
        async with Pair(tmp_path) as p:
            p.a.previews = True
            link = p.a.issue("pull", album)
            # Ten ids, so two requests; one twice, one that the share does not hold.
            wanted = lambda items: [*(i["id"] for i in items), items[0]["id"], "elsewhere", "../x"]  # noqa: E731
            out = await fetch(p.b, link, tmp_path / "in", choose=choose, previews=wanted)
            assert {i["status"] for i in out["items"]} == {"saved", "skipped"}, out

    run(go())
    assert seen == {
        "album/cat.png": {"format": "png", "width": 2, "height": 2},
        "album/bomb.png": "too_large",
        "album/moving.png": "too_large",
        "album/a.svg": "unsupported",
        "album/page.html": "unsupported",
        "album/big.png": "too_large",
        "album/note.txt": "unsupported",
        "elsewhere": "unauthorized",
    }
    assert tree(tmp_path / "in") == {"album": None, "album/cat.png": png(2, 2), "album/note.txt": b"note"}


def test_previews_need_both_peers_to_turn_them_on(tmp_path):
    (tmp_path / "cat.png").write_bytes(png(2, 2))
    offers = []

    async def choose(offer):
        offers.append(offer)
        return True

    async def go():
        async with Pair(tmp_path) as p:
            link = p.a.issue("pull", tmp_path / "cat.png")
            await fetch(p.b, link, tmp_path / "in", choose=choose, previews=lambda items: [items[0]["id"]])

    run(go())
    assert "previews" not in offers[0]


def sending(item, stuck=True, *, fetch=True) -> list:
    """What a sender of `item`, a picture, says when it is asked for its preview once and its
    person cancels soon after. With `stuck`, the preview never gets all the way out."""
    from peerdrop_py.v2 import send
    from peerdrop_py.v2.pause import Stops

    class Stuck:
        limits, writing, said, request = None, False, [], True

        async def say(self, message):
            self.said.append(message)
            if message["type"] == "x-preview_data" and stuck:
                self.writing = True  # as `session.Control` marks a frame that is half out
                await asyncio.Event().wait()

        async def hear(self):
            if self.request:
                self.request = False
                return {"type": "x-preview_request", "transfer_id": "t", "items": ["1"]}
            await asyncio.Event().wait()

    class Peer:
        def _wishes(self):
            return Stops()

    offer = {"type": "offer", "transfer_id": "t", "items": [item]}

    def open_picture():
        assert fetch, "a push must not read a file for a preview"
        return io.BytesIO(png(2, 2))

    out = send.Sending(Peer(), offer, {item["id"]: open_picture}, False)
    out.control = Stuck()  # ty: ignore[invalid-assignment]
    if fetch:
        out.previews = preview.Budget(asyncio.Semaphore(preview.AT_ONCE))

    async def over():
        await asyncio.sleep(0.1)

    out._over = over
    asyncio.run(out.run())
    return out.control.said  # ty: ignore[missing-attribute]


def test_preview_request_in_a_push_is_malformed_before_reading_the_file():
    item = {"id": "1", "kind": "file", "path": "a.png", "size": 57}
    with pytest.raises(Malformed):
        sending(item, fetch=False)


def test_a_cancel_never_lands_inside_a_preview():
    """A preview cut off by a cancel is not followed by the cancel (§3.1): the stream ends."""
    item = {"id": "1", "kind": "file", "path": "a.png", "size": 57}
    assert [m["type"] for m in sending(item)] == ["offer", "x-preview_data"]


def test_only_a_file_has_a_preview():
    """Whatever is behind another kind, such as a link (§11.5)."""
    file = {"id": "1", "kind": "file", "path": "a.png", "size": 57}
    assert sending(file, stuck=False)[1]["width"] == 2
    link = {"id": "1", "kind": "symlink", "path": "a.png", "size": 57}
    assert sending(link, stuck=False)[1]["reason"] == "unauthorized"


@pytest.mark.parametrize("text,mime", [("Café ☕\n", "text/plain"), ("https://example.invalid/å", "text/uri-list")])
def test_minimal_push_keeps_utf8_and_url_hints_inert(tmp_path, monkeypatch, text, mime):
    from peerdrop_py.v2 import capability, send
    from test_v2_code import without_a_token

    gather = send.gather

    def hinted(*args, **kwargs):
        items, sources = gather(*args, **kwargs)
        items[0]["mime"] = mime
        return items, sources

    monkeypatch.setattr(capability, "ours", lambda *args: [])
    monkeypatch.setattr(send, "gather", hinted)
    inbox = tmp_path / "in"
    prompts = []

    async def ask(offer):
        prompts.append(offer)
        assert "previews" not in offer
        assert not (inbox / "message.txt").exists()
        return True

    async def go():
        async with Pair(tmp_path) as p:
            p.a.inbox, p.a.ask = inbox, ask
            result = await send.push(p.b, without_a_token(p.a), text=text)
            assert [item["status"] for item in result["items"]] == ["saved"]

    run(go())
    assert len(prompts) == 1
    (item,) = prompts[0]["items"]
    assert (item["kind"], item["mime"], item["size"]) == ("file", mime, len(text.encode()))
    assert tree(inbox) == {"message.txt": text.encode()}


def test_preview_waits_for_an_authorized_fetch_and_precedes_selection(tmp_path, monkeypatch):
    from dataclasses import replace

    from peerdrop_py.v2.session import Control
    from test_v2_code import without_a_token

    picture = tmp_path / "picture.png"
    picture.write_bytes(png(2, 2))
    order = []
    original = Control.say

    async def record(self, message):
        order.append(message["type"])
        await original(self, message)

    monkeypatch.setattr(Control, "say", record)

    async def choose(offer):
        order.append("selection")
        assert offer["previews"][0][1][1] == picture.read_bytes()
        return True

    async def go():
        async with Pair(tmp_path) as p:
            p.a.previews = True
            inbox = tmp_path / "in"

            async def request(link):
                return await fetch(p.b, link, inbox, choose=choose, previews=lambda items: [items[0]["id"]])

            refused = await request(replace(without_a_token(p.a), mode="pull"))
            assert refused.get("declined") == "unauthorized"
            assert set(order).isdisjoint({"offer", "selection", "x-preview_request", "x-preview_data"})
            order.clear()
            result = await request(p.a.issue("pull", picture))
            assert result["items"][0]["status"] == "saved"

    run(go())
    expected = ["fetch", "offer", "x-preview_request", "x-preview_data", "selection", "accept", "complete"]
    assert [event for event in order if event in expected] == expected


@pytest.mark.parametrize("cancel", [False, True], ids=["timeout", "cancel"])
def test_a_slow_preview_holds_its_place_until_the_file_read_ends(monkeypatch, cancel):
    """Stopping the wait leaves the file worker running. A second session should still see busy."""
    import threading

    async def go():
        gate = asyncio.Semaphore(1)
        loop = asyncio.get_running_loop()
        started = asyncio.Event()
        finish = threading.Event()

        def stalled():
            loop.call_soon_threadsafe(started.set)
            finish.wait(5)
            raise OSError("late read error")

        normal_timeout = preview.READ_WITHIN
        if not cancel:
            monkeypatch.setattr(preview, "READ_WITHIN", 0)
        task = asyncio.create_task(preview.Budget(gate).answer("t", "1", stalled, 57))
        second = preview.Budget(gate)
        try:
            await asyncio.wait_for(started.wait(), 3)
            if cancel:
                task.cancel()
                with pytest.raises(asyncio.CancelledError):
                    await task
            else:
                assert (await task)["reason"] == "internal"
            reply = await second.answer("t", "2", lambda: io.BytesIO(png(2, 2)), 57)
            assert reply.get("reason") == "busy"
            assert second.given == 0
        finally:
            finish.set()
        await asyncio.wait_for(gate.acquire(), 3)
        assert gate.locked()
        gate.release()
        monkeypatch.setattr(preview, "READ_WITHIN", normal_timeout)
        assert (await second.answer("t", "2", lambda: io.BytesIO(png(2, 2)), 57))["width"] == 2

    asyncio.run(go())
