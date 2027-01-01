"""The web page in real browsers: what it keeps, what it does after a reload, and how it hands a file
to the downloads. The other side is the script of the kit or a second browser.

    PEERDROP_WEB=<folder of the page> PEERDROP_WEB_TOOL=<the example `web`> uv run pytest browser -n 2

crates/peerdrop-web/examples/web.rs makes both. A browser that Playwright does not have is skipped,
but for Chromium.
"""

import asyncio
import json
import os
import shutil
import subprocess
import sys
import time
from contextlib import asynccontextmanager, suppress
from pathlib import Path
from urllib.parse import quote

import pytest
from blake3 import blake3
from compatibility import BROWSER
from iroh import iroh_ffi as iroh
from peerdrop_kit.browser import TEST_MODE, WebPeer, serve
from peerdrop_kit.checks import CAPABILITIES, TRANSFER, file, hear, meet, offer, say, stream
from peerdrop_kit.remote import FORGETFUL
from peerdrop_kit.script import Connection, Run, content
from peerdrop_py import rules
from peerdrop_py.v2 import link as links
from peerdrop_py.v2.data import Header
from peerdrop_py.v2.identity import fingerprint
from playwright.async_api import async_playwright, expect
from playwright.sync_api import sync_playwright

GROUP = 16384
BIG = {"pattern": 40 * GROUP + 5}
DIGEST = {"$digest_of": BIG, "length": None}
CAPS = [c for c in CAPABILITIES if c != "token"]
MIB = 1 << 20

# Damages or lists what the page keeps, while it has the file closed.
FLIP = """async (at) => {
  const [folder] = await Array.fromAsync((await navigator.storage.getDirectory()).values());
  for await (const [name, file] of folder.entries()) {
    if (!/^[0-9a-f]{32}-[0-9a-f]{32}$/.test(name)) continue;
    const byte = new Uint8Array(await (await file.getFile()).slice(at, at + 1).arrayBuffer())[0];
    const to = await file.createWritable({ keepExistingData: true });
    await to.write({ type: "write", position: at, data: new Uint8Array([byte ^ 1]) });
    await to.close();
    return name;
  }
}"""
# A browser that takes a download only when the test says so.
SLOW_BROWSER = """async () => {
while (!navigator.serviceWorker.controller) await new Promise((r) => setTimeout(r, 20));
Object.defineProperty(HTMLIFrameElement.prototype, "src", { set(url) {
  window.download = fetch(url).then((answer) => answer.body.getReader());
} });
}"""
NO_STORAGE = """navigator.storage.getDirectory = () =>
  Promise.reject(new DOMException("not in this window", "SecurityError"));\n"""

# What the page says of its storage. Only the first may promise that a stopped transfer goes on.
KEEPS = (
    "Files are kept only in this browser. Download the ones you want to keep. "
    "Files without recovery information may start over."
)
HANDS_ON = (
    "Files go to your downloads. This page cannot see whether they are saved there. If the transfer stops, "
    "it starts again from the beginning."
)


@pytest.fixture(scope="session")
def site():
    return Path(os.environ["PEERDROP_WEB"])


def test_bundle_matches_the_current_checkout(site):
    for asset in (Path(__file__).resolve().parents[2] / "web/peer").iterdir():
        assert (site / asset.name).read_bytes() == asset.read_bytes(), asset.name


@pytest.fixture(scope="session")
def relay():
    tool = [os.environ["PEERDROP_WEB_TOOL"], "relay"]
    with subprocess.Popen(tool, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as running:
        assert running.stdin and running.stdout  # both are pipes
        yield running.stdout.readline().strip()
        running.stdin.close()


class Sender(Run):
    """The script of the kit, at the web page `peer`."""

    def __init__(self, relay, folder, peer):
        super().__init__({"role": "acceptor", "steps": [], "setup": {}}, folder, v2=True)
        self.relay, self.page, self.heard = relay, peer, []

    async def step(self, step):
        if "connect" not in step:
            return await super().step(step)
        on = step["on"]
        there = iroh.EndpointAddr(iroh.EndpointId.from_string(self.page.id), self.relay, [])
        conn = await (await self.endpoint(on[0])).connect(there, self.alpn())
        self.connections[on] = Connection(on[0], conn, await conn.open_bi())

    async def hear(self, on, type=None):
        self.heard.append(await super().hear(on, type))
        return self.heard[-1]

    def asked(self, t=TRANSFER) -> list:
        """The groups of the first item that the page asked for, in order."""
        said = [m for m in self.heard if m and m.get("transfer_id") == t]
        ranges = [r for m in said for r in (m["items"][0]["ranges"] if m["type"] == "accept" else m.get("ranges", ()))]
        return [group for start, end in ranges for group in range(start, end)]

    async def play(self, *steps):
        for step in steps:
            await self.step(step)

    async def hello(self, on="a") -> dict:
        connect, hello, _ = meet(CAPS, on)
        await self.play(connect, hello)
        return await self.hear(on)

    async def called(self):
        """The page opens the connection for a send or a fetch."""
        endpoint = await self.endpoint("a")
        async with asyncio.timeout(20):
            conn = await (await (await endpoint.accept_next()).accept()).connect()
            self.connections["a"] = Connection("a", conn, await conn.accept_bi())
        return await self.hear("a")

    async def asks(self, *items, on="a", t=TRANSFER, yes=True, **more):
        """Offers, and the person in the page answers."""
        self.page.events[:] = [e for e in self.page.events if e["event"] != "asked"]
        await self.play(offer(*items, on=on, t=t, **more))
        asked = await self.page.until(lambda e: e["event"] == "asked")
        expected = fingerprint(asked["peer"])
        card = self.page.page.locator(f"#question-{asked['question']}")
        await card.get_by_text(f"Sender fingerprint: {expected}.", exact=True).wait_for(timeout=5000)
        await self.page.answer(asked["question"], yes)
        return await self.hear(on)


@asynccontextmanager
async def opened(kind, site, relay, folder, **more):
    async with async_playwright() as playwright:
        browser = getattr(playwright, kind)
        if kind != "chromium" and not Path(browser.executable_path).exists():
            pytest.skip(f"Playwright has no {kind} here")
        peer = WebPeer(browser, site, folder / "peer")
        try:
            async with asyncio.timeout(120):
                assert await peer.open(relay=relay, **more), peer.ready
                yield peer, Sender(relay, folder, peer)
        finally:
            await peer.close()


def browsers(*kinds):
    return pytest.mark.parametrize("kind", kinds or ("chromium", "firefox", "webkit"))


def needs_storage(peer):
    if not peer.ready["durable"]:
        pytest.skip(f"{peer.kind.name} gives this page no storage of its own here")


async def reload(peer):
    peer.events.clear()
    await peer.page.reload()
    assert await peer.started(), peer.ready


# --- With storage ---


@browsers()
def test_peers_sending_the_same_delivery_have_separate_controls(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            needs_storage(peer)
            # The first letter selects a fresh authenticated endpoint.
            for on in ("a", "b"):
                await sender.hello(on)
                accepted = await sender.asks(file(f"{on}.txt"), on=on, delivery_id="same")
                assert accepted["type"] == "accept", accepted
            buttons = peer.page.locator("#running").get_by_role("button", name="Cancel")
            await expect(buttons).to_have_count(2)
            # The newest row is first. Stop only a, then let b finish.
            await buttons.last.click()
            await peer.until(lambda e: e["event"] == "received" and e["cancelled"])
            await expect(peer.page.locator("#running li").last).to_contain_text(
                "1 file stopped before the end. The transfer was cancelled."
            )
            await expect(buttons).to_have_count(1)
            await sender.play(stream(on="b"), hear("complete", on="b", items=[{"id": "1", "status": "saved"}]))
            await expect(buttons).to_have_count(0)
            assert await peer.files() == {"b.txt": b"hello"}

    asyncio.run(go())


@browsers()
def test_a_withdrawn_question_cannot_be_answered_later(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            await sender.hello()
            await sender.play(offer(file()))
            asked = await peer.until(lambda e: e["event"] == "asked")
            await sender.play(say("cancel", transfer_id=TRANSFER))
            await peer.until(lambda e: e["event"] == "gone" and e["question"] == asked["question"])
            await expect(peer.page.locator("#questions li")).to_have_count(0)
            await peer.call("answer", question=asked["question"], accept=True)
            await expect(peer.page.locator("#running button")).to_have_count(0)

    asyncio.run(go())


@browsers()
def test_after_a_reload_only_what_is_missing_or_damaged_comes_again(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            needs_storage(peer)
            me = peer.id
            hello = await sender.hello()
            assert {"pause", "bao_ranges"} <= set(hello["capabilities"])
            item = file("folder/big.bin", 40 * GROUP + 5) | {"blake3": await sender.value(DIGEST, "a")}
            accept = await sender.asks(item, delivery_id="d1")
            assert accept["items"][0]["ranges"]
            # The range that holds group 24 stops in the middle, and nothing follows it.
            half = {"group": 24, "times": 1, "cut": 4 * GROUP, "hold": True}
            await sender.send_ranges("a", {"transfer_id": TRANSFER, "item": "1", "content": BIG, "change": half})
            # The page stores what arrives in batches, so how much of that range it keeps varies.
            # Its progress says how much it has: after the last group, whole groups from the start.
            await asyncio.sleep(3)
            done = max(e["done"] for e in peer.events if e.get("event") == "progress" and "done" in e)
            kept = (done - 5) // GROUP
            before = sender.asked()

            await reload(peer)
            assert peer.id == me
            await peer.page.evaluate(FLIP, 5 * GROUP + 100)

            assert await sender.hello("a2")
            accept = await sender.asks(item, on="a2", t="t2", delivery_id="d1")
            await sender.send_ranges("a2", {"transfer_id": "t2", "item": "1", "content": BIG})
            complete = await sender.hear("a2", "complete")
            after = sender.asked("t2")
            assert sorted(before) == list(range(41))
            # The damaged group, and what it had not said it kept. The size was proved by the last group.
            assert after == [5, *range(after[1], 40)] and after[1] >= kept > 5, (kept, after)
            assert complete["items"] == [{"id": "1", "status": "saved"}]

            await reload(peer)
            assert await peer.files() == {"folder/big.bin": content(BIG)}
            assert await peer.call("unfinished") == {"files": 0, "bytes": 0}

    asyncio.run(go())


ESTIMATE = "    const { quota, usage } = await navigator.storage.estimate();\n"
# The quota that the test writes into `quota.txt`, and what the browser says is used.
SMALL_QUOTA = '    const quota = Number(await (await fetch("quota.txt", { cache: "no-store" })).text());\n    const { usage } = await navigator.storage.estimate();\n'
USAGE = "navigator.storage.estimate().then(({ usage }) => usage)"


@browsers()
def test_a_resume_needs_room_only_for_what_is_missing_and_none_is_promised_twice(kind, site, relay, tmp_path):
    """Chromium and Firefox count the holes of a file as used, so only what grows needs room."""
    size = 40 * GROUP + 5
    page = tmp_path / "site"
    shutil.copytree(site, page)
    opfs = (page / "opfs.js").read_text(encoding="utf-8")
    (page / "opfs.js").write_text(opfs.replace(ESTIMATE, SMALL_QUOTA), encoding="utf-8")
    (page / "quota.txt").write_text(str(1 << 40))

    async def go():
        async with opened(kind, page, relay, tmp_path) as (peer, sender):
            needs_storage(peer)

            async def leave_room(bytes):
                (page / "quota.txt").write_text(str(await peer.page.evaluate(USAGE) + bytes))

            item = file("big", size) | {"blake3": await sender.value(DIGEST, "a")}
            await sender.hello()
            await sender.asks(item, delivery_id="d1")
            # The last group comes first, so the part is as long as the file, with holes.
            half = {"group": 24, "times": 1, "cut": 4 * GROUP, "hold": True}
            await sender.send_ranges("a", {"transfer_id": TRANSFER, "item": "1", "content": BIG, "change": half})
            await asyncio.sleep(0.5)
            await reload(peer)
            assert (await peer.call("unfinished"))["bytes"] >= size

            # Less than the file, but all that is missing fits in its holes.
            await leave_room(size // 2)
            await sender.hello("a2")
            accept = await sender.asks(item, on="a2", t="t2", delivery_id="d1")
            assert accept["type"] == "accept", accept
            await sender.send_ranges("a2", {"transfer_id": "t2", "item": "1", "content": BIG})
            await sender.play(hear("complete", on="a2", items=[{"id": "1", "status": "saved"}]))

            # Room for one more file, and two ask at once: the second is not promised the same room.
            await leave_room(size + size // 2)
            other = file("other", size) | {"blake3": await sender.value(DIGEST, "a")}
            await sender.hello("a3")
            assert (await sender.asks(other, on="a3", t="t3", delivery_id="d3"))["type"] == "accept"
            await sender.hello("a4")
            declined = await sender.asks(other, on="a4", t="t4", delivery_id="d4")
            assert declined["type"] == "decline" and declined["reason"] == "storage_full", declined
            await expect(peer.page.locator("#running button")).to_have_count(1)

    asyncio.run(go())


KEEP = "  async keep(name, about) {\n"
KEPT = "      this.#log.change({ file: exact, to: file });\n"
# The worker says so, and goes no further: as a page that is closed there.
STOP = '    postMessage({ event: "boundary" });\n    await new Promise(() => {});\n'


def stopping(site, to, at):
    """The same page, but its store stops at `at` the first time a file gets its name."""
    shutil.copytree(site, to)
    opfs = (to / "opfs.js").read_text(encoding="utf-8")
    assert opfs.count(at) == 1
    (to / "opfs.js").write_text(
        opfs.replace(at, at + STOP if at == KEEP else at + STOP.replace("    ", "      ")), encoding="utf-8"
    )
    return to


@browsers()
@pytest.mark.parametrize("boundary", ("before_the_name", "after_the_name", "after_the_result"))
def test_a_save_that_was_interrupted_is_not_saved_twice(kind, boundary, site, relay, tmp_path):
    """A reload at each step of giving a file its name, then the sender tries again."""
    at = {"before_the_name": KEEP, "after_the_name": KEPT}.get(boundary)
    page = stopping(site, tmp_path / "site", at) if at else site
    item = file() | {"blake3": rules.blake3(b"hello").hexdigest()}

    async def go():
        async with opened(kind, page, relay, tmp_path) as (peer, sender):
            needs_storage(peer)
            await sender.hello()
            await sender.asks(item, delivery_id="d1")
            await sender.play(stream())
            if at:
                await peer.until(lambda e: e["event"] == "boundary")
                (tmp_path / "site" / "opfs.js").write_bytes((site / "opfs.js").read_bytes())
            else:
                await sender.play(hear("complete", items=[{"id": "1", "status": "saved"}]))
            await reload(peer)

            await sender.hello("a2")
            await sender.play(offer(item, on="a2", t="t2", delivery_id="d1"))
            heard = asyncio.ensure_future(sender.hear("a2"))
            asked = asyncio.ensure_future(peer.until(lambda e: e["event"] == "asked"))
            await asyncio.wait({heard, asked}, return_when=asyncio.FIRST_COMPLETED)
            was_asked = asked.done()
            if was_asked:
                await peer.answer(asked.result()["question"])
            asked.cancel()
            said = await heard
            if said["type"] == "accept":
                await sender.play(stream(on="a2", t="t2", offset=said["items"][0].get("offset", 0)))
                said = await sender.hear("a2", "complete")
            assert said["items"] == [{"id": "1", "status": "saved"}], said
            # Only a name that was not given yet makes the person decide again.
            assert was_asked == (boundary == "before_the_name")
            assert await peer.files() == {"a.txt": b"hello"}
            await reload(peer)
            assert await peer.files() == {"a.txt": b"hello"}
            assert await peer.call("unfinished") == {"files": 0, "bytes": 0}

    asyncio.run(go())


@browsers()
def test_browser_name_collisions(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, _):
            cases = [
                ("STRASSE.txt", "Straße.txt", "Straße (2).txt"),
                ("σ", "ς", "ς (2)"),
                ("é", "e\u0301", "e\u0301 (2)"),
                ("a", "A/b", "A (2)/b"),
                ("A/b", "a", "a (2)"),
                ("A/b", "a/c", "a/c"),
            ]
            for old, incoming, expected in cases:
                result = await peer.page.evaluate(
                    """async ([old, incoming]) => {
                        const {Paths} = await import("./opfs.js");
                        const paths = new Paths();
                        paths.add({path: old});
                        return paths.free(incoming);
                    }""",
                    [old, incoming],
                )
                assert result == expected
            result = await peer.page.evaluate(
                """async () => {
                    const {Paths} = await import("./opfs.js");
                    const paths = new Paths();
                    const parent = {path: "a", folder: true};
                    const child = {path: "A/b"};
                    paths.add(parent);
                    paths.add(child);
                    paths.remove(parent);
                    const taken = paths.free("a");
                    paths.remove(child);
                    const free = paths.free("a");
                    for (let i = 0; i < 2000; i++) paths.add({path: paths.free("a.txt")});
                    const next = paths.free("a.txt");
                    const afterFailure = paths.free("a.txt");
                    paths.remove({path: "a (3).txt"});
                    return [taken, free, next, afterFailure, paths.free("a.txt")];
                }"""
            )
            assert result == ["a (2)", "a", "a (2001).txt", "a (2001).txt", "a (3).txt"]

    asyncio.run(go())


@browsers()
def test_files_whose_names_collide_keep_the_files_from_before(kind, site, relay, tmp_path):
    """Through the page: a file and a folder of one name, in both orders, and two
    spellings of one name. What came first keeps its name and its bytes."""

    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            needs_storage(peer)
            sent = ["x", "X/b", "Y/b", "y", "é.txt", "é.txt", "other.txt"]
            for n, path in enumerate(sent):
                on, t, text = f"a{n}", f"t{n}", f"file {n}"
                await sender.hello(on)
                await sender.asks(file(path, len(text)), on=on, t=t)
                await sender.play(
                    stream({"text": text}, on=on, t=t), hear("complete", on=on, items=[{"id": "1", "status": "saved"}])
                )
            assert await peer.files() == {
                "x": b"file 0",
                "X (2)/b": b"file 1",
                "Y/b": b"file 2",
                "y (2)": b"file 3",
                "é.txt": b"file 4",
                "é (2).txt": b"file 5",
                "other.txt": b"file 6",
            }
            await reload(peer)
            assert len(await peer.files()) == len(sent)

    asyncio.run(go())


@browsers()
def test_a_saved_file_can_be_downloaded_and_removed(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            needs_storage(peer)
            page = peer.page
            for n in (1, 2):  # two transfers with a file of one name
                await sender.hello(f"a{n}")
                await sender.asks(file(), on=f"a{n}", t=f"t{n}")
                await sender.play(
                    stream({"text": f"hell{n}"}, on=f"a{n}", t=f"t{n}"),
                    hear("complete", on=f"a{n}", items=[{"id": "1", "status": "saved"}]),
                )
            assert await peer.files() == {"a.txt": b"hell1", "a (2).txt": b"hell2"}
            # Check the name on the detached link before the browser can change it.
            await page.evaluate("""() => {
                const click = HTMLAnchorElement.prototype.click;
                HTMLAnchorElement.prototype.click = function () {
                    window.requestedName = this.download;
                    return click.call(this);
                };
            }""")
            async with page.expect_download() as coming:
                await page.get_by_role("button", name="Download a (2).txt").click()
            download = await coming.value
            assert Path(await download.path()).read_bytes() == b"hell2"
            assert await page.evaluate("window.requestedName") == "a (2).txt"
            if kind == "webkit" and sys.platform == "linux":  # WebKit replaces the space.
                assert download.suggested_filename in ("a (2).txt", "a_(2).txt")
            else:
                assert download.suggested_filename == "a (2).txt"
            await page.get_by_role("button", name="Remove a.txt").click()
            await page.get_by_text("a.txt was removed.").wait_for()
            await reload(peer)
            assert await peer.files() == {"a (2).txt": b"hell2"}

    asyncio.run(go())


@browsers("chromium")
def test_the_browser_deletes_the_storage(kind, site, relay, tmp_path):
    """As when a person deletes the data of the site, or the browser needs room."""

    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            me = peer.id
            await sender.hello()
            item = file("big", 40 * GROUP + 5) | {"blake3": await sender.value(DIGEST, "a")}
            await sender.asks(item, delivery_id="d1")
            session = await peer.context.new_cdp_session(peer.page)
            origin = peer.url.split("/?")[0]
            await session.send("Storage.clearDataForOrigin", {"origin": origin, "storageTypes": "all"})
            heard = []
            peer.events.clear()

            async def send():  # nothing is called saved from here on
                await sender.send_ranges("a", {"transfer_id": TRANSFER, "item": "1", "content": BIG})
                heard.append(await sender.hear("a"))

            sending = asyncio.ensure_future(send())
            await peer.until(lambda e: e["event"] == "storage_lost")
            await peer.until(lambda e: e["event"] == "ready")
            sending.cancel()
            await asyncio.gather(sending, return_exceptions=True)
            assert not [h for h in heard if h and h["type"] == "complete" and h["items"][0]["status"] == "saved"]
            # It is a new peer, which works.
            peer.id = links.parse(await peer.page.input_value("#link")).peer
            assert peer.id != me
            await sender.hello("a2")
            await sender.asks(file(), on="a2", t="t2")
            await sender.play(
                stream(on="a2", t="t2"), hear("complete", on="a2", items=[{"id": "1", "status": "saved"}])
            )
            assert await peer.files() == {"a.txt": b"hello"}

    asyncio.run(go())


# delivery.rs checks the newest 500 records and the 30-day limit when the next
# delivery starts with 550 records already on hand. Seed copies instead of waiting a month.
SEED = """(store, { kept, aged, fill }) => {
  const record = JSON.parse(store.load(kept).split("\\n")[0]);
  if (aged) {
    // The journal takes its time from the last complete line.
    const lines = store.load(aged).split("\\n").map(line => JSON.stringify({ ...JSON.parse(line), touched_ms: 1 }));
    store.save(aged, lines.join("\\n"));
  }
  const before = store.list("got-").length;
  for (const [key, delivery, touched_ms] of fill) store.save(key, JSON.stringify({ ...record, delivery, touched_ms }));
  return [before, store.list("got-").length];
}"""


@browsers("chromium", "firefox")
def test_the_page_forgets_old_deliveries_by_age_and_by_count(kind, site, relay, tmp_path):
    saved = [{"id": "1", "status": "saved"}]
    hour_ms = 60 * 60 * 1000
    limit = 30 * 24 * hour_ms

    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            needs_storage(peer)
            await sender.hello()
            await sender.asks(file("kept.txt"), delivery_id="kept")
            them = next(e["peer"] for e in peer.events if e["event"] == "asked")
            await sender.play(stream(), hear("complete", items=saved))

            def key(delivery):
                # Key::new in delivery.rs. The sender can ask about these copies over the wire.
                return "got-" + blake3(f"{them}\0{delivery}".encode()).hexdigest()[:32]

            def copies(prefix, count, age_ms):
                now = int(time.time() * 1000)
                return [[key(f"{prefix}-{n}"), f"{prefix}-{n}", now - age_ms - n * 1000] for n in range(count)]

            async def check(on, *, ended=(), unknown=()):
                await sender.hello(on)
                for state, deliveries in (("ended", ended), ("unknown", unknown)):
                    for delivery in deliveries:
                        await sender.play(
                            say("delivery_check", on, delivery_id=delivery),
                            hear("delivery_status", on, delivery_id=delivery, state=state),
                        )

            # Stop with at least one whole group of a second file on disk.
            item = file("old.bin", 40 * GROUP + 5) | {"blake3": await sender.value(DIGEST, "a")}
            await sender.hello("a2")
            await sender.asks(item, on="a2", t="t2", delivery_id="old")
            peer.events.clear()
            half = {"group": 24, "times": 1, "cut": 4 * GROUP, "hold": True}
            await sender.send_ranges("a2", {"transfer_id": "t2", "item": "1", "content": BIG, "change": half})
            await peer.until(lambda e: e["event"] == "progress" and e.get("done", 0) > GROUP + 5)

            # Fewer than 500 fresh records. A count limit alone would keep stale-0.
            fill = copies("fresh", 448, hour_ms) + copies("stale", 100, limit + hour_ms)
            assert await peer.edit_storage(SEED, {"kept": key("kept"), "aged": key("old"), "fill": fill}) == [2, 550]
            assert (await peer.call("unfinished"))["bytes"] > GROUP
            await check("a3", ended=["stale-0"])
            await sender.asks(file("new.txt"), on="a3", t="t3", delivery_id="new")
            await sender.play(stream(on="a3", t="t3"), hear("complete", on="a3", items=saved))
            await check("a4", ended=["kept", "fresh-0", "fresh-447"], unknown=["stale-0", "stale-99", "old"])

            # The forgotten part cannot be reused. Count requests after the last range arrives.
            await sender.asks(item, on="a4", t="t4", delivery_id="old")
            await sender.send_ranges("a4", {"transfer_id": "t4", "item": "1", "content": BIG})
            await sender.play(hear("complete", on="a4", items=saved))
            assert sorted(sender.asked("t4")) == list(range(41))
            assert (await peer.files())["old.bin"] == content(BIG)

            # 448 fresh copies plus kept, new and old. Only 49 more fit before the cutoff.
            more = copies("more", 99, limit - hour_ms)
            assert await peer.edit_storage(SEED, {"kept": key("kept"), "fill": more}) == [451, 550]
            await sender.hello("a5")
            await sender.asks(file("newer.txt"), on="a5", t="t5", delivery_id="newer")
            await sender.play(stream(on="a5", t="t5"), hear("complete", on="a5", items=saved))
            await check("a6", ended=["kept", "old", "new", "fresh-447", "more-48"], unknown=["more-49", "more-98"])

    asyncio.run(go())


@browsers()
def test_a_second_tab_leaves_the_first_alone(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            needs_storage(peer)
            first, me = peer.page, peer.id
            peer.page = await peer.context.new_page()
            assert not await peer.load()
            assert peer.ready["inUse"]
            await peer.page.get_by_text("PeerDrop is open in another tab.").wait_for()
            await first.close()
            peer.events.clear()
            await peer.page.get_by_role("button", name="Try again").click()
            assert await peer.started() and peer.id == me

    asyncio.run(go())


# --- Without storage ---


@browsers()
def test_a_browser_without_storage_says_so_and_calls_nothing_saved(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path, storage="downloads") as (peer, sender):
            assert not peer.ready["durable"]
            hello = await sender.hello()
            assert not {"pause", "bao_ranges"} & set(hello["capabilities"])
            async with peer.page.expect_download() as coming:
                item = file("folder/big – 1.bin", 40 * GROUP + 5) | {"blake3": await sender.value(DIGEST, "a")}
                accept = await sender.asks(item, delivery_id="d1")
                assert not accept["items"][0].get("ranges")
                await sender.play(stream(BIG), hear("complete", items=[{"id": "1", "status": "received"}]))
            download = await coming.value
            assert Path(await download.path()).read_bytes() == content(BIG)
            if kind != "webkit":  # Playwright's does not tell the name of any download
                assert download.suggested_filename == "big – 1.bin"
            assert await peer.files() == {}

    asyncio.run(go())


@browsers()
def test_a_download_that_is_wrong_or_cut_off_fails_and_starts_again_after_a_reload(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path, storage="downloads") as (peer, sender):
            me = peer.id
            await sender.hello()
            async with peer.page.expect_download() as coming:
                await sender.asks(file("big", 40 * GROUP + 5))
                await sender.play(
                    stream(BIG, trailer="wrong"),
                    hear("complete", items=[{"id": "1", "status": "failed", "reason": "hash_mismatch"}]),
                )
            assert await (await coming.value).failure()

            # The page goes away in the middle of the next one.
            await sender.hello("a1")
            async with peer.page.expect_download() as coming:
                await sender.asks(file("big", 40 * GROUP + 5), on="a1", t="t2", delivery_id="d2")
                await sender.play(stream(BIG, on="a1", t="t2", send=30 * GROUP, end="open"))
            await reload(peer)
            assert await (await coming.value).failure()

            assert peer.id == me
            await sender.hello("a2")
            async with peer.page.expect_download() as coming:
                accept = await sender.asks(file("big", 40 * GROUP + 5), on="a2", t="t3", delivery_id="d2")
                assert not accept["items"][0].get("offset")
                await sender.play(
                    stream(BIG, on="a2", t="t3"), hear("complete", on="a2", items=[{"id": "1", "status": "received"}])
                )
            assert Path(await (await coming.value).path()).read_bytes() == content(BIG)

    asyncio.run(go())


async def pour(sender, size, written):
    """Sends zeros as fast as the page takes them."""
    to = await sender.connections["a"].conn.open_uni()
    sender.connections["a"].streams.append(to)
    await to.write_all(Header(TRANSFER, "1", 0, size).encode())
    piece = bytes(MIB)
    for _ in range(size // MIB):
        await to.write_all(piece)
        written.append(MIB)
    await to.write_all(rules.blake3(bytes(size)).digest())
    await to.finish()


@browsers()
def test_a_slow_download_holds_the_sender_back_and_not_the_file(kind, site, relay, tmp_path):
    size = 64 * MIB

    async def go():
        async with opened(kind, site, relay, tmp_path, storage="downloads") as (peer, sender):
            page = peer.page
            await page.evaluate(SLOW_BROWSER)
            await sender.hello()
            await sender.asks(file("zeros", size))
            written = []
            pouring = asyncio.ensure_future(pour(sender, size, written))
            while not await page.evaluate("Boolean(window.download)"):
                await asyncio.sleep(0.05)
            # What the transports and the browser hold, and then no more.
            before = -1
            while before != sum(written):
                before = sum(written)
                await asyncio.sleep(2)
            # Firefox and WebKit take all that a service worker has, and hold it outside of the page.
            assert before < size / 2 or kind != "chromium"
            got = await page.evaluate("""async () => {
              const from = await window.download;
              for (let got = 0; ; ) {
                const { done, value } = await from.read();
                if (done) return got;
                got += value.length;
              }
            }""")
            assert got == size, written
            await pouring
            await sender.play(hear("complete", items=[{"id": "1", "status": "received"}]))
            memory = await peer.call("memory")
            assert memory < 32 * MIB

    asyncio.run(go())


@browsers()
def test_a_download_that_the_browser_gives_up_is_not_received(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path, storage="downloads") as (peer, sender):
            await peer.page.evaluate(SLOW_BROWSER)
            await sender.hello()
            await sender.asks(file("big", 40 * GROUP + 5))
            # Firefox can buffer the whole download before the page reads a byte.
            half = 20 * GROUP
            await sender.play(stream(BIG, send=half, end="open"))
            while not await peer.page.evaluate("Boolean(window.download)"):
                await asyncio.sleep(0.05)
            await peer.page.evaluate("window.download.then((from) => from.cancel())")
            data = content(BIG)
            to = sender.connections["a"].open.pop()
            with suppress(iroh.IrohError):  # The receiver may have stopped the stream.
                await to.write_all(data[half:] + rules.blake3(data).digest())
                await to.finish()
            await sender.play(hear("complete", items=[{"id": "1", "status": "failed", "reason": "not_saved"}]))

    asyncio.run(go())


@browsers()
def test_a_window_that_refuses_storage_uses_downloads(kind, site, relay, tmp_path):
    async def go():
        async with async_playwright() as playwright:
            browser = getattr(playwright, kind)
            if kind != "chromium" and not Path(browser.executable_path).exists():
                pytest.skip(f"Playwright has no {kind} here")
            peer = WebPeer(browser, refusing(site, tmp_path / "site"), tmp_path / "peer")
            try:
                assert await peer.open(relay=relay)
                assert not peer.ready["durable"]
                sender = Sender(relay, tmp_path, peer)
                hello = await sender.hello()
                assert not {"pause", "bao_ranges"} & set(hello["capabilities"])
            finally:
                await peer.close()

    asyncio.run(go())


def refusing(site, to):
    """The same page in a browser that answers as some private windows do."""
    to.mkdir()
    for one in site.iterdir():
        text = one.read_bytes()
        (to / one.name).write_bytes(
            text.replace(b"\nlet peer;", NO_STORAGE.encode() + b"\nlet peer;") if one.name == "worker.js" else text
        )
    return to


@browsers()
@pytest.mark.parametrize("way", ("kept", "handed_on", "refused"))
def test_storage_limits_are_known_before_the_person_decides(kind, way, site, relay, tmp_path):
    async def go():
        page = refusing(site, tmp_path / "site") if way == "refused" else site
        more = {"storage": "downloads"} if way == "handed_on" else {}
        async with opened(kind, page, relay, tmp_path, **more) as (peer, sender):
            if way == "kept":
                needs_storage(peer)
            assert peer.ready["durable"] == (way == "kept")
            says = KEEPS if way == "kept" else HANDS_ON
            hello = await sender.hello()
            await expect(peer.page.locator("#mode")).to_have_text(says)

            async def card(name, t, delivery):
                peer.events.clear()
                item = file(name, 40 * GROUP + 5)
                await sender.play(offer(item, t=t, delivery_id=delivery))
                asked = await peer.until(lambda e: e["event"] == "asked")
                shown = peer.page.locator(f"#question-{asked['question']}")
                await expect(shown.get_by_text(says, exact=True)).to_be_visible()
                assert await peer.files() == {}, "nothing is written before an answer"
                return asked["question"]

            question = await card("no.bin", TRANSFER, "d1")
            await peer.answer(question, False)
            await sender.play(hear("decline", reason="user_declined"))
            assert await peer.files() == {}

            # What it tells the sender and the person afterwards agrees with that.
            assert ("pause" in hello["capabilities"]) == (way == "kept")
            await sender.play(*meet(CAPS, "b"))
            peer.events.clear()
            await sender.play(offer(file("yes.bin", 40 * GROUP + 5), on="b", delivery_id="d2"))
            asked = await peer.until(lambda e: e["event"] == "asked")
            await peer.answer(asked["question"])
            await sender.play(hear("accept", on="b"), stream(BIG, on="b"))
            status = "saved" if way == "kept" else "received"
            await sender.play(hear("complete", on="b", items=[{"id": "1", "status": status}]))
            said = (
                "1 file saved."
                if way == "kept"
                else "1 file went to your downloads. Check there that they are complete."
            )
            await expect(peer.page.locator("#running").get_by_text(said, exact=True)).to_be_visible()

    asyncio.run(go())


# --- The person asks for a share ---


@browsers()
@pytest.mark.parametrize("storage", ("durable", "downloads"))
def test_a_shared_link_waits_for_fetch_and_consent_with_either_storage(kind, storage, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path, storage=storage) as (peer, sender):
            if storage == "durable":
                needs_storage(peer)
            page = peer.page
            link = links.write(rules.Link(await sender.id_of("a"), "pull", [], [], None))
            await page.evaluate("(fragment) => location.hash = fragment", quote(link, safe=""))
            review = page.get_by_role("button", name="Review shared files")
            await expect(review).to_be_visible()
            assert "#" not in page.url
            assert link not in await page.content()
            await review.press("Enter")
            hello = await sender.called()
            assert ("pause" in hello["capabilities"]) == (storage == "durable")
            await sender.play(
                meet(CAPS)[1],
                hear("fetch", transfer_id="$t"),
                offer(file(), file("skip.txt", id="2"), t="$t", delivery_id="d1"),
            )
            asked = await peer.until(lambda e: e["event"] == "asked")
            assert await peer.files() == {}
            card = page.locator(f"#question-{asked['question']}")
            await expect(card.get_by_text(KEEPS if storage == "durable" else HANDS_ON)).to_be_visible()
            await peer.answer(asked["question"], only=["1"])
            accepted = await sender.hear("a")
            assert [item["id"] for item in accepted["items"]] == ["1"]
            status = "saved" if storage == "durable" else "received"
            complete = hear("complete", items=[{"id": "1", "status": status}, {"id": "2", "status": "skipped"}])
            if storage == "durable":
                await sender.play(stream(t="$t"), complete)
                assert await peer.files() == {"a.txt": b"hello"}
            else:
                async with page.expect_download() as coming:
                    await sender.play(stream(t="$t"), complete)
                assert Path(await (await coming.value).path()).read_bytes() == b"hello"
                assert await peer.files() == {}
            await sender.play({"on": "a", "hang_up": True})
            await expect(page.locator("#running button")).to_have_count(0)
            await expect(page.locator("#running")).to_contain_text("1 file skipped")

    asyncio.run(go())


@browsers("chromium")
@pytest.mark.parametrize("storage", ("durable", "downloads"))
def test_cancelling_a_fetch_retires_the_unanswered_prompt_with_either_storage(kind, storage, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path, storage=storage) as (peer, sender):
            page = peer.page
            await page.set_viewport_size({"width": 320, "height": 640})
            link = links.write(rules.Link(await sender.id_of("a"), "pull", [], [], None))
            await page.locator("#from").fill(link)
            await page.locator("#from").press("Enter")
            await sender.called()
            await sender.play(meet(CAPS)[1], hear("fetch", transfer_id="$t"), offer(file(), t="$t"))
            await peer.until(lambda e: e["event"] == "asked")
            await expect(page.locator("#questions h2")).to_be_focused()
            for scheme in ("dark", "light"):
                await page.emulate_media(color_scheme=scheme)
                assert await page.evaluate("document.documentElement.scrollWidth <= innerWidth")
            await page.get_by_role("button", name="Cancel").press("Enter")
            await sender.play(hear("decline", reason="user_declined"), {"on": "a", "finish": True})
            await expect(page.locator("#questions")).to_be_empty()
            await expect(page.locator("#running")).to_contain_text("cancelled")
            assert await peer.files() == {}

    asyncio.run(go())


@browsers("chromium")
@pytest.mark.parametrize("storage", ("durable", "downloads"))
def test_the_page_only_accepts_files_it_has_shown_in_either_storage(kind, storage, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path, storage=storage) as (peer, sender):
            await sender.hello()
            await sender.play(offer(*(file(f"{i}.txt", id=str(i)) for i in range(1, 402))))
            await peer.until(lambda e: e["event"] == "asked")
            card = peer.page.locator("#questions")
            await expect(card.get_by_role("checkbox")).to_have_count(200)
            await expect(card.get_by_role("button", name="Receive 200 of 401 files")).to_be_visible()
            await card.get_by_role("button", name="Show the next 200 files").click(timeout=3000)
            await expect(card.get_by_role("checkbox")).to_have_count(400)
            await card.get_by_role("button", name="Receive 400 of 401 files").click(timeout=3000)
            accepted = await sender.hear("a")
            assert [item["id"] for item in accepted["items"]] == [str(i) for i in range(1, 401)]

    asyncio.run(go())


@browsers("chromium")
@pytest.mark.parametrize(
    "reason, expected",
    [
        ("no_answer", "No one answered"),
        ("busy", "busy"),
        ("too_large", "too large"),
        ("storage_full", "enough room"),
    ],
)
def test_the_page_explains_the_fetch_reason(kind, reason, expected, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            link = links.write(rules.Link(await sender.id_of("a"), "pull", [], [], None))
            await peer.page.locator("#from").fill(link)
            await peer.page.locator("#from").press("Enter")
            await sender.called()
            await sender.play(meet(CAPS)[1], hear("fetch", transfer_id="$t"))
            await sender.play(say("decline", transfer_id="$t", reason=reason), {"on": "a", "finish": True})
            await expect(peer.page.locator("#running")).to_contain_text(expected)

    asyncio.run(go())


@browsers("chromium")
def test_an_interrupted_fetch_needs_consent_on_another_attempt(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            needs_storage(peer)
            page = peer.page
            link = links.write(rules.Link(await sender.id_of("a"), "pull", [], [], None))
            await page.locator("#from").fill(link)
            await page.locator("#from").press("Enter")
            for attempt in range(2):
                await sender.called()
                await sender.play(meet(CAPS)[1])
                request = await sender.hear("a")
                if attempt:
                    assert request["delivery_id"] == "d1"
                await sender.play(offer(file(), t=request["transfer_id"], delivery_id="d1"))
                await expect(page.locator("#questions h2")).to_be_visible()
                if attempt:
                    await page.get_by_role("button", name="Decline").click()
                    await sender.play(hear("decline", reason="user_declined"))
                    break
                await page.get_by_role("button", name="Receive", exact=True).click()
                await sender.play(hear("accept"), {"on": "a", "hang_up": True})
                again = page.get_by_role("button", name="Try again")
                await expect(again).to_be_visible()
                await expect(page.locator("#from")).to_have_value("")
                assert link not in await page.content()
                await again.press("Enter")
            assert await peer.files() == {}

    asyncio.run(go())


@browsers("chromium")
def test_an_interrupted_push_asks_the_sender_to_restart(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            await sender.hello()
            assert (await sender.asks(file()))["type"] == "accept"
            await sender.play({"on": "a", "hang_up": True})
            await expect(peer.page.locator("#running")).to_contain_text("Ask the sender")
            await expect(peer.page.locator("#running button")).to_have_count(0)

    asyncio.run(go())


@browsers("chromium")
def test_a_reload_does_not_accept_a_replacement_share_with_durable_storage(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            needs_storage(peer)
            page = peer.page
            link = links.write(rules.Link(await sender.id_of("a"), "pull", [], [], None))

            async def request():
                await page.locator("#from").fill(link)
                await page.locator("#from").press("Enter")
                await sender.called()
                await sender.play(meet(CAPS)[1])
                message = await sender.hear("a")
                assert message["type"] == "fetch"
                return message

            first = await request()
            item = file("part.bin", 40 * GROUP + 5)
            await sender.play(offer(item, t=first["transfer_id"], delivery_id="original"))
            asked = await peer.until(lambda e: e["event"] == "asked")
            await peer.answer(asked["question"])
            await sender.play(hear("accept"), stream(BIG, t=first["transfer_id"], send=20 * GROUP, end="open"))
            await peer.until(lambda e: e["event"] == "progress" and e.get("done", 0) > 0)
            await reload(peer)
            second = await request()
            assert second["delivery_id"] == "original"
            await sender.play(
                offer(item, t=second["transfer_id"], delivery_id="changed"),
                hear("decline", reason="user_declined"),
                {"on": "a", "finish": True},
            )
            await expect(page.locator("#running")).to_contain_text("This share changed")
            assert not any(e["event"] == "asked" for e in peer.events)
            assert await peer.files() == {}

    asyncio.run(go())


@browsers("chromium")
@pytest.mark.parametrize("storage", ("durable", "downloads"))
def test_a_replaced_invitation_and_wrong_direction_with_either_storage(kind, storage, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path, storage=storage) as (peer, sender):
            page = peer.page
            push = links.write(rules.Link(await sender.id_of("a"), "push", [], [], None))
            await page.goto("about:blank")
            await page.goto(peer.url + "#" + quote(push, safe=""))
            use = page.get_by_role("button", name="Use this receiver")
            await expect(use).to_be_visible()
            assert "#" not in page.url
            await expect(page.locator("#to")).to_have_value("")
            await page.evaluate("location.hash = '%E0%A4%A'")
            await expect(use).to_be_hidden()
            assert "#" not in page.url
            await page.locator("#from").fill(push)
            await page.locator("#from").press("Enter")
            await expect(page.locator("#from")).to_have_attribute("aria-invalid", "true")
            await expect(page.locator("#running")).to_be_empty()
            pull = links.write(rules.Link(await sender.id_of("a"), "pull", [], [], None))
            await page.locator("#from").fill("https://example.test/#" + quote(pull, safe=""))
            await page.locator("#from").press("Enter")
            await sender.called()
            await sender.play(meet(CAPS)[1], hear("fetch", transfer_id="$t"))
            await sender.play(offer(file(), t="$t", delivery_id="d1"))
            asked = await peer.until(lambda e: e["event"] == "asked")
            await peer.answer(asked["question"], False)
            await sender.play(hear("decline", reason="user_declined"), {"on": "a", "finish": True})
            await expect(page.locator("#running button")).to_have_count(0)
            await expect(page.locator("#from")).to_have_value("")
            assert await peer.files() == {}

    asyncio.run(go())


# --- The person sends ---


@browsers("chromium")
@pytest.mark.parametrize("storage", ("durable", "downloads"))
def test_installed_share_target_experiment_with_either_storage(kind, storage, site, relay, tmp_path):
    """Exercise multipart intake locally. The ordinary page registers no share target."""
    stage = """async () => {
      const body = new FormData();
      body.append("files", new File(["one"], "a.txt"));
      body.append("files", new File(["two"], "b.txt"));
      body.set("to", "ignore this text");
      const post = new Request(location.href, { method: "POST", body });
      const form = await post.formData();
      const selection = new DataTransfer();
      for (const file of form.getAll("files")) {
        if (file instanceof File) selection.items.add(file);
      }
      document.getElementById("send").reset();
      document.getElementById("chosen").files = selection.files;
    }"""

    async def go():
        async with opened(kind, site, relay, tmp_path, storage=storage) as (peer, sender):
            page = peer.page
            receiver = page.locator("#to")
            link = links.write(rules.Link(await sender.id_of("a"), "push", [], [], None))
            await receiver.fill(link)
            await page.evaluate(stage)
            await expect(receiver).to_have_value("")
            assert await page.locator("#chosen").evaluate("input => input.files.length") == 2
            await page.get_by_role("button", name="Clear selection").press("Enter")
            assert await page.locator("#chosen").evaluate("input => input.files.length") == 0
            await page.evaluate(stage)
            send = page.get_by_role("button", name="Send", exact=True)
            await send.click()
            await expect(receiver).to_be_focused()
            await expect(page.locator("#running")).to_be_empty()
            await receiver.fill(link)
            await send.click()
            await sender.called()
            await sender.play(meet()[1])
            offer = await sender.hear("a")
            assert [i["path"] for i in offer["items"]] == ["a.txt", "b.txt"]
            await sender.play(say("decline", transfer_id=offer["transfer_id"], reason="user_declined"))
            await expect(page.locator("#running button")).to_have_count(0)

    asyncio.run(go())


@browsers()
def test_file_dates_in_the_offer(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            page = peer.page
            await page.get_by_label("Files", exact=True).evaluate(
                """input => {
                    const selection = new DataTransfer();
                    for (const lastModified of [-2000, 0, 2000, 2 ** 53]) {
                        selection.items.add(new File(["x"], String(lastModified), {lastModified}));
                    }
                    input.files = selection.files;
                    input.dispatchEvent(new Event("change", {bubbles: true}));
                }"""
            )
            link = links.write(rules.Link(await sender.id_of("a"), "push", [], [], None))
            await page.get_by_label("Link of the receiver").fill(link)
            await page.get_by_role("button", name="Send").click()
            await sender.called()
            await sender.play(meet()[1])
            offered = await sender.hear("a")
            await sender.play(say("decline", transfer_id=offered["transfer_id"], reason="user_declined"))
            items = {i["path"]: i for i in offered["items"]}
            assert "modified_ms" not in items["-2000"]
            assert items["0"]["modified_ms"] == 0 and items["2000"]["modified_ms"] == 2000
            assert "modified_ms" not in items[str(2**53)]

    asyncio.run(go())


@browsers()
def test_the_person_sends_a_file(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            page = peer.page
            (tmp_path / "a.txt").write_text("hello")
            await page.get_by_label("Files", exact=True).set_input_files(tmp_path / "a.txt")
            await page.get_by_label("Link of the receiver").fill("peerdrop://v2/nonsense")
            await page.get_by_role("button", name="Send").click()
            await page.get_by_text("This is not a PeerDrop link.").wait_for()
            link = links.write(rules.Link(await sender.id_of("a"), "push", [], [], None))
            await page.get_by_label("Link of the receiver").fill(link)
            await page.get_by_role("button", name="Send").click()
            hello = await sender.called()
            assert hello["device_kind"] == "web"
            await sender.play(
                meet()[1], hear("offer", transfer_id="$t", items=[{"id": "$i", "path": "a.txt", "size": 5}]),
                say("accept", transfer_id="$t", items=[{"id": "$i"}]),
                {"on": "a", "receive": {"transfer_id": "$t", "item": "$i", "content": {"text": "hello"}}},
                say("complete", transfer_id="$t", items=[{"id": "$i", "status": "saved"}]),
            )  # fmt: skip
            await page.get_by_text("Sending 1 file: 1 file delivered.").wait_for()

    asyncio.run(go())


@browsers()
def test_chosen_files_with_one_name_all_arrive_under_their_own(kind, site, relay, tmp_path):
    """v2 §6.3: two folders can each hold a file of that name, and a browser tells only the name."""

    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            for folder in ("one", "two"):
                (tmp_path / folder).mkdir()
                (tmp_path / folder / "a.txt").write_text(folder)
            (tmp_path / "a (2).txt").write_text("numbered")
            chosen = [tmp_path / "one/a.txt", tmp_path / "two/a.txt", tmp_path / "a (2).txt"]
            link = links.write(rules.Link(await sender.id_of("a"), "push", [], [], None))
            await peer.page.get_by_label("Files", exact=True).set_input_files(chosen)
            await peer.page.get_by_label("Link of the receiver").fill(link)
            await peer.page.get_by_role("button", name="Send").click()
            await sender.called()
            await sender.play(meet()[1])
            offered = await sender.hear("a")
            items = offered["items"]
            assert [item["path"] for item in items] == ["a.txt", "a (3).txt", "a (2).txt"]
            assert len({item["id"] for item in items}) == 3
            await sender.play(say("decline", transfer_id=offered["transfer_id"], reason="user_declined"))

    asyncio.run(go())


@browsers()
@pytest.mark.parametrize("stop", ("paused", "cancelled"))
def test_the_sender_sees_what_was_left_out(kind, stop, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            chosen = [tmp_path / name for name in ("a.txt", "b.txt", "c.txt")]
            for path in chosen:
                path.write_text("hello")
            link = links.write(rules.Link(await sender.id_of("a"), "push", [], [], None))
            await peer.page.get_by_label("Files", exact=True).set_input_files(chosen)
            await peer.page.get_by_label("Link of the receiver").fill(link)
            await peer.page.get_by_role("button", name="Send").click()
            await sender.called()
            await sender.play(meet()[1])
            offered = await sender.hear("a")
            t, ids = offered["transfer_id"], [item["id"] for item in offered["items"]]
            ends = [{"id": one, "status": status} for one, status in zip(ids, ("saved", "skipped", stop), strict=True)]
            await sender.play(
                say("accept", transfer_id=t, items=[{"id": one} for one in (ids[0], ids[2])]),
                {"on": "a", "receive": {"transfer_id": t, "item": ids[0], "content": {"text": "hello"}}},
            )
            said = "1 file delivered. 1 file skipped. 1 file stopped before the end."
            if stop == "cancelled":
                await sender.play(say("cancel", transfer_id=t, reason="user_cancelled"))
                said += " The transfer was cancelled."
            await sender.play(say("complete", transfer_id=t, items=ends))
            row = peer.page.locator("#running li")
            await expect(row).to_contain_text(said)

    asyncio.run(go())


@browsers()
def test_a_receive_that_does_not_fit_says_so(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path, max=10) as (peer, sender):
            await sender.hello()
            declined = await sender.asks(file("big.bin", 40 * GROUP + 5))
            assert (declined["type"], declined["reason"]) == ("decline", "too_large")
            row = peer.page.locator("#running li")
            await expect(row).to_contain_text("This transfer is too large.")

    asyncio.run(go())


@browsers("chromium")
def test_full_storage_never_hides_the_saved_files(kind, site, relay, tmp_path):
    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            needs_storage(peer)
            await sender.hello()
            await sender.asks(file("kept.bin", 40 * GROUP + 5))
            await sender.play(stream(BIG))
            await peer.until(lambda e: e["event"] == "received")
            tell = await peer.context.new_cdp_session(peer.page)
            origin = peer.url.partition("/?")[0]
            used = await peer.page.evaluate(USAGE)
            await tell.send("Storage.overrideQuotaForOrigin", {"origin": origin, "quotaSize": used})
            before = peer.id
            await reload(peer)
            assert (peer.ready["durable"], peer.id) == (True, before)
            # Only here can the person make room again.
            await peer.page.get_by_role("button", name="Remove kept.bin").click()
            await peer.page.get_by_text("kept.bin was removed.").wait_for()
            await reload(peer)
            assert peer.ready["durable"] and await peer.files() == {}

    asyncio.run(go())


# The browser cannot use one file this time: the page's own test file, or what a stopped transfer left.
BAD_FILE = """for (const [of, call] of [["probe", "createSyncAccessHandle"], ["half", "getFile"]]) {
  const real = FileSystemFileHandle.prototype[call];
  FileSystemFileHandle.prototype[call] = function () {
    return this.name === "%s" && this.name === of
      ? Promise.reject(new DOMException("cannot read it", "UnknownError")) : real.call(this);
  };
}\n"""
LEAVE_HALF = """async () => {
  const [folder] = await Array.fromAsync((await navigator.storage.getDirectory()).values());
  await folder.getFileHandle("half", { create: true });
}"""


@browsers()
@pytest.mark.parametrize("bad", ("probe", "half"))
def test_one_file_that_cannot_be_used_never_hides_the_saved_files(kind, bad, site, relay, tmp_path):
    page = tmp_path / "site"
    shutil.copytree(site, page)

    async def go():
        async with opened(kind, page, relay, tmp_path) as (peer, sender):
            needs_storage(peer)
            await sender.hello()
            await sender.asks(file("kept.bin", 40 * GROUP + 5))
            await sender.play(stream(BIG))
            await peer.until(lambda e: e["event"] == "received")
            await peer.page.evaluate(LEAVE_HALF)
            before = peer.id
            worker = (page / "worker.js").read_text(encoding="utf-8")
            (page / "worker.js").write_text(worker.replace("\nlet peer;", f"\n{BAD_FILE % bad}\nlet peer;"), "utf-8")
            await reload(peer)
            assert (peer.ready["durable"], peer.id) == (True, before)
            assert await peer.files() == {"kept.bin": content(BIG)}

    asyncio.run(go())


@browsers()
@pytest.mark.parametrize("storage", ("durable", "downloads"))
def test_page_and_native_library_exchange_one_file_each_way(kind, storage, site, relay, tmp_path):
    """These two peers both allow the test relay. The private-only CLI has its own refusal test."""
    tool = os.environ["PEERDROP_WEB_TOOL"]
    path = tmp_path / "payload.bin"
    path.write_bytes(os.urandom(MIB + 3))

    async def go():
        async with opened(kind, site, relay, tmp_path, storage=storage) as (page, _):
            if storage == "durable":
                needs_storage(page)
            assert page.ready["durable"] == (storage == "durable")
            with subprocess.Popen([tool, "send", relay, page.id, path], stdout=subprocess.PIPE) as sender:
                try:
                    asked = await page.until(lambda e: e["event"] == "asked")
                    if page.ready["durable"]:
                        await page.answer(asked["question"])
                        status = "saved"
                    else:
                        async with page.page.expect_download() as coming:
                            await page.answer(asked["question"])
                        download = await coming.value
                        assert Path(await download.path()).read_bytes() == path.read_bytes()
                        status = "received"
                    out, _ = await asyncio.to_thread(sender.communicate, timeout=30)
                    assert sender.returncode == 0 and json.loads(out)["arrived"] is True
                finally:
                    if sender.poll() is None:
                        sender.kill()
            result = await page.until(lambda e: e["event"] == "received")
            assert [(i["path"], i["status"]) for i in result["items"]] == [(path.name, status)]
            if status == "saved":
                await reload(page)
                assert await page.files() == {path.name: path.read_bytes()}

            folder = tmp_path / "native"
            with subprocess.Popen([tool, "receive", relay, page.id, folder], stdout=subprocess.PIPE) as receiver:
                try:
                    assert receiver.stdout
                    peer = (await asyncio.to_thread(receiver.stdout.readline)).decode().strip()
                    await page.send(links.write(rules.Link(peer, "push", [], [], None)), [path], "back")
                    # Windows WebKit can take another 40 s to get the receipt after all_sent.
                    await page.until(
                        lambda e: (
                            e.get("delivery") == "back" and (e.get("state") == "all_sent" or e["event"] == "ended")
                        )
                    )
                    receipt = await page.until(lambda e: e["event"] == "ended" and e["delivery"] == "back", seconds=60)
                    assert receipt["items"] == [{"path": path.name, "end": "saved"}]
                    out, _ = await asyncio.to_thread(receiver.communicate, timeout=30)
                    assert receiver.returncode == 0 and json.loads(out)["saved"] is True
                    assert (folder / "inbox" / path.name).read_bytes() == path.read_bytes()
                finally:
                    if receiver.poll() is None:
                        receiver.kill()

    asyncio.run(go())


@browsers()
def test_two_browser_profiles_exchange_a_file_in_both_directions(kind, site, relay, tmp_path):
    """The real page at both ends, with separate identities and only the test relay."""

    async def send(source, destination, path):
        link = links.write(rules.Link(destination.id, "push", [], [], None))
        page = source.page
        await page.get_by_label("Files", exact=True).set_input_files(path)
        await page.get_by_label("Link of the receiver").fill(link)
        await page.get_by_role("button", name="Send").click()
        asked = await destination.until(lambda e: e["event"] == "asked")
        assert asked["peer"] == source.id
        if destination.ready["durable"]:
            await destination.answer(asked["question"])
            status = "saved"
        else:
            async with destination.page.expect_download() as coming:
                await destination.answer(asked["question"])
            download = await coming.value
            assert Path(await download.path()).read_bytes() == path.read_bytes()
            status = "received"
        result = await destination.until(lambda e: e["event"] == "received")
        receipt = await source.until(lambda e: e["event"] == "ended")
        assert receipt["delivery"] == result["delivery"]
        assert receipt["items"] == [{"path": path.name, "end": status}]
        assert [item["status"] for item in result["items"]] == [status]
        if status == "saved":
            assert await destination.files() == {path.name: path.read_bytes()}

    async def go():
        async with (
            opened(kind, site, relay, tmp_path / "first") as (first, _),
            opened("chromium", site, relay, tmp_path / "second") as (second, _),
        ):
            assert first.id != second.id
            path = tmp_path / "round trip – 1.bin"
            path.write_bytes(os.urandom(MIB + 17))
            await send(first, second, path)
            await send(second, first, path)

    asyncio.run(go())


# --- Connections ---


@browsers("chromium")
def test_places_for_connections_come_back_however_the_connections_end(kind, site, relay, tmp_path):
    """More attempts than the page lets into their handshake at once (64, as the native peer),
    that end done or failed: afterwards an ordinary transfer still works. Pushing out is
    checked in `crates/peerdrop/src/node.rs`, where the page's code is."""

    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            there = iroh.EndpointAddr(iroh.EndpointId.from_string(peer.id), sender.relay, [])
            endpoint = await sender.endpoint("z")

            async def attempt(alpn):
                with suppress(iroh.IrohError):
                    conn = await endpoint.connect(there, alpn)
                    conn.close(0, b"")

            for alpn in (sender.alpn(), b"not-peerdrop"):
                async with asyncio.timeout(60):
                    await asyncio.gather(*(attempt(alpn) for _ in range(80)))
            await sender.hello()
            await sender.asks(file())
            await sender.play(stream(), hear("complete", items=[{"id": "1", "status": "saved"}]))

    asyncio.run(go())


# --- The question ---


@browsers()
def test_the_question_works_with_a_keyboard_and_names_the_sender_key(kind, site, relay, tmp_path):
    """What a screen reader hears of it, and a person who uses no mouse."""

    async def go():
        async with opened(kind, site, relay, tmp_path) as (peer, sender):
            page = peer.page
            await sender.hello()
            await sender.play(offer(file("a.txt"), file("b.txt", id="2")))
            # Worked out by the Python peer, from the key alone.
            known = f"Sender fingerprint: {fingerprint(await sender.id_of('a'))}."
            card = page.get_by_role("listitem", name="Someone wants to send you 2 files")
            await expect(card).to_be_visible()
            await expect(card.get_by_text(known, exact=True)).to_be_visible()
            receive = card.get_by_role("button", name="Receive")
            # Also heard by one who goes straight to the button.
            told = f"{known} {KEEPS if peer.ready['durable'] else HANDS_ON}"
            await expect(receive).to_have_accessible_description(told)
            await expect(card.get_by_role("button", name="Decline", exact=True)).to_have_accessible_description(told)
            for name in ("a.txt (5 bytes)", "b.txt (5 bytes)"):
                await expect(card.get_by_role("checkbox", name=name)).to_be_checked()

            # Only the keyboard: the first stop is the question, then its parts in order.
            await page.locator("body").focus()
            stops = []
            for _ in range(4):
                await page.keyboard.press("Tab")
                stops.append(
                    await page.evaluate(
                        "document.activeElement.closest('label')?.textContent ?? document.activeElement.textContent"
                    )
                )
                if stops[-1] == "b.txt (5 bytes)":
                    await page.keyboard.press("Space")
            assert stops == ["a.txt (5 bytes)", "b.txt (5 bytes)", "Receive 1 of 2 files", "Decline"]
            await page.keyboard.press("Shift+Tab")
            await expect(receive).to_be_focused()
            await page.keyboard.press("Enter")
            accept = await sender.hear("a")
            assert [item["id"] for item in accept["items"]] == ["1"], accept
            # The question is gone, and the focus went where the transfer is shown.
            await expect(page.locator("#transfers-title")).to_be_focused()

    asyncio.run(go())


# --- Test settings ---

# A worker that only remembers how the page started it.
STARTED_WITH = """window.Worker = class {
  constructor() {
    window.started = new Promise((resolve) => (this.postMessage = ({ do: what, ...more }) => what === "start" && resolve(more)));
  }
};"""


@browsers()
def test_settings_in_the_address_work_only_in_test_mode(kind, site, tmp_path):
    """A page on `localhost` is normal use too (interop/web/README.md)."""
    query = "?relay=http://127.0.0.1:9/&storage=downloads&receive=no&max=5"

    async def go():
        async with async_playwright() as playwright:
            browser = getattr(playwright, kind)
            if kind != "chromium" and not Path(browser.executable_path).exists():
                pytest.skip(f"Playwright has no {kind} here")
            server = serve(site)
            launched = await browser.launch()
            try:
                started = {}
                for test_mode in (False, True):
                    context = await launched.new_context()
                    await context.add_init_script(STARTED_WITH + (TEST_MODE if test_mode else ""))
                    page = await context.new_page()
                    for host in ("127.0.0.1", "localhost"):
                        await page.goto(f"http://{host}:{server.server_port}/{query}")
                        said = await page.evaluate("window.started")
                        started[test_mode, host] = {k: said.get(k) for k in ("relay", "downloads", "open", "maxBytes")}
                    await context.close()
            finally:
                await launched.close()
                server.shutdown()
            normal = {"relay": None, "downloads": False, "open": True, "maxBytes": None}
            tested = {"relay": "http://127.0.0.1:9/", "downloads": True, "open": False, "maxBytes": 5}
            assert started == {
                (False, "127.0.0.1"): normal,
                (False, "localhost"): normal,
                (True, "127.0.0.1"): tested,
                (True, "localhost"): tested,
            }

    asyncio.run(go())


# --- The kit ---


@pytest.mark.parametrize("storage", ("durable", "handed_off"))
def test_the_kit_finds_nothing_wrong(storage, site, relay):
    """A few of its checks. `kit.py --role browser-peer` runs them all, in half an hour."""
    only = [
        *BROWSER[f"browser-{storage}"][1],
        "scenario.a_fetch_by_token",
        "scenario.a_fetch_is_answered_in_pages",
        "scenario.a_fetch_of_an_open_share",
        "scenario.a_fetch_that_is_declined",
        "scenario.a_peer_without_fetch_is_not_asked",
        "scenario.a_fetch_that_gets_another_delivery",
        "scenario.complete_is_lost_and_the_delivery_is_found",
        "scenario.two_attempts_at_once_save_one_copy",
        "scenario.each_transfer_has_its_own_receipt",
        "scenario.a_part_of_a_forgotten_delivery_is_not_used",
        "scenario.a_forgotten_delivery_is_unknown",
    ]
    if storage == "durable":
        # Exercise incoming controls through the adapter as well as the
        # scenarios in the published sample. Each needs the local operation.
        only += [
            "scenario.a_receiver_cancels",
            "scenario.a_receiver_pauses_one",
            "scenario.a_cut_manifest_goes_on_after_a_restart",
            "scenario.a_cut_manifest_goes_on_in_other_pages",
        ]
    check_kit(site, relay, storage, only)


@pytest.mark.parametrize("storage", ("durable", "handed_off"))
def test_firefox_stops_at_a_changed_file_and_remembers_a_crash(storage, site, relay):
    with sync_playwright() as playwright:
        if not Path(playwright.firefox.executable_path).exists():
            pytest.skip("Playwright has no firefox here")
    only = ["scenario.a_file_that_changed_is_cut_short", "scenario.a_file_is_sent"]
    if storage == "durable":
        only += [
            "scenario.a_cut_manifest_goes_on_after_a_restart",
            "scenario.a_cut_manifest_goes_on_in_other_pages",
            "scenario.what_a_crash_cut_short_is_unknown",
            "scenario.an_unknown_item_is_taken_again",
            "scenario.a_part_of_a_forgotten_delivery_is_not_used",
            "scenario.a_forgotten_delivery_is_unknown",
        ]
    assert check_kit(site, relay, storage, only, "--firefox") == set(only)


def check_kit(site, relay, storage, only, *flags):
    here = Path(__file__).resolve().parents[1]
    adapter = ["python", here / "adapters/browser_peer.py", site, *flags]
    if storage == "handed_off":
        adapter.append("--downloads")
    command = [sys.executable, here / "kit.py", "--role", "browser-peer", "--relay", relay, "--jobs", "1"]
    command += [x for id in only for x in ("--only", id)]
    run = subprocess.run(
        [*command, "--", *map(str, adapter)], capture_output=True, encoding="utf-8", stdin=subprocess.DEVNULL
    )
    report = json.loads(run.stdout)
    other = [c for c in report.get("checks", [report]) if c.get("status") != "pass"]
    if storage == "handed_off" and "scenario.each_transfer_has_its_own_receipt" in only:
        # The live receipt must match before this check restarts the browser.
        assert run.returncode == 3, other
        missing = "downloads have no durable delivery records"
        assert sorted((c["test_id"], c["status"], c["reason"]) for c in other) == [
            ("scenario.a_forgotten_delivery_is_unknown", "unsupported", missing),
            ("scenario.a_part_of_a_forgotten_delivery_is_not_used", "unsupported", missing),
            ("scenario.each_transfer_has_its_own_receipt", "unsupported", FORGETFUL),
        ]
    else:
        assert run.returncode == 0 and not other, other
    assert report["peer"]["storage"] == storage
    return {check["test_id"] for check in report["checks"]}
