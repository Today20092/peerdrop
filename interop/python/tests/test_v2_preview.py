"""Previews of a share that is fetched (§11.5): the vectors of preview-v2.json, and two peers."""

import asyncio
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


def answers(budget, opener=lambda: __import__("io").BytesIO(png(2, 2))):
    return asyncio.run(budget.answer("t", "1", opener)).get("reason")


def test_previews_are_refused_beyond_two_at_once_and_a_session_gets_so_many():
    busy = asyncio.Semaphore(0)
    assert answers(preview.Budget(busy)) == "busy"
    budget = preview.Budget(asyncio.Semaphore(preview.AT_ONCE))
    assert [answers(budget) for _ in range(preview.PER_SESSION)] == [None] * preview.PER_SESSION
    assert answers(budget) == "busy"
    assert answers(budget, None) == "unauthorized", "an item of no offer is no file to it"


def test_a_preview_that_is_not_what_it_says_is_dropped():
    sent = preview.answer_of("t", "1", {"format": "png", "width": 2, "height": 2}, png(2, 2))
    assert preview.shown(sent)[0]["width"] == 2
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
