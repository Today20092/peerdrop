"""The kit's adapter for the web page: python browser_peer.py SITE [--downloads] [--vectors] [--firefox]

On a crash, stop the peer's worker in both browsers, then kill Chromium.
A page is only reached by a relay, so
the kit needs --relay. `--downloads` takes the page's storage away.
"""

import asyncio
import json
import os
import shutil
import sys
from pathlib import Path
from urllib.parse import urljoin

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from peerdrop_kit.adapter import Unsupported, event, serve
from peerdrop_kit.browser import WebPeer
from peerdrop_kit.browser import serve as serve_site
from peerdrop_py import rules
from peerdrop_py.v2 import link as links
from playwright.async_api import async_playwright

SENT = "kit"  # the id of a transfer that the kit gives none
FETCH = "kit-fetch"
# Match delivery.rs prune and the CLI adapter. Leave the identity, tokens and partial files in place.
# Only a dedicated worker can open the page's storage.
FORGET = """async (opfs) => {
  const code = `import { Opfs } from ${JSON.stringify(opfs)};
    const store = await Opfs.start(() => {}, () => {});
    const records = ["got-", "gave-", "will-"].flatMap(prefix => store.list(prefix));
    for (const key of records) store.remove(key);
    postMessage(records.length);`;
  const url = URL.createObjectURL(new Blob([code], { type: "text/javascript" }));
  const worker = new Worker(url, { type: "module" });
  try {
    return await new Promise((resolve, reject) => {
      worker.onmessage = ({ data }) => resolve(data);
      worker.onerror = () => reject(new Error("could not forget the delivery"));
    });
  } finally {
    worker.terminate(); // which lets go of the storage for the page
    URL.revokeObjectURL(url);
  }
}"""


class Adapter:
    peer: WebPeer  # from `open` on

    def __init__(self, site, downloads, vectors=False, firefox=False):
        self.site, self.downloads = site, downloads
        self.firefox = firefox
        self.vectors = vectors
        self.offers, self.incoming, self.tasks, self.shown = {}, {}, set(), set()

    async def describe(self):
        return {"name": "peerdrop-web", "version": "0.1.0", "storage": "handed_off" if self.downloads else "durable"}

    async def open(self, side, home, inbox, strangers, max_bytes, relay=None):
        if not relay:
            raise Unsupported("a page in a browser is only reached by a relay: give the kit --relay")
        self.inbox, self.home = Path(inbox), Path(home)
        self.offers.clear()
        self.incoming.clear()
        # What is shown again after a crash comes from the browser, and not from here.
        for old in self.inbox.iterdir():
            shutil.rmtree(old) if old.is_dir() else old.unlink()
        playwright = await async_playwright().start()
        kind = playwright.firefox if self.firefox else playwright.chromium
        self.peer = WebPeer(kind, self.site, home, self.heard)
        wanted = {"relay": relay}
        wanted |= {"storage": "downloads"} if self.downloads else {}
        wanted |= {"receive": "no"} if side == "initiator" or strangers != "ask" else {}
        wanted |= {"max": max_bytes} if max_bytes is not None else {}
        if not await self.peer.open(**wanted):
            raise RuntimeError(self.peer.ready)
        if self.peer.ready["durable"] == self.downloads:
            raise RuntimeError("the page chose another storage")
        self.peer.page.on("download", lambda download: self.later(self.take(download)))
        await self.show(await self.peer.call("files"))
        return {"peer_id": self.peer.id}

    def later(self, work):
        task = asyncio.ensure_future(work)
        self.tasks.add(task)
        task.add_done_callback(self.tasks.discard)

    def heard(self, said):
        match said["event"]:
            case "asked":
                self.offers[str(said["question"])] = said
                event("asked", question=str(said["question"]))
            case "gone" | "interrupted" | "received":
                if "question" in said:
                    self.offers.pop(str(said["question"]), None)
                self.incoming.pop(said["operation"], None)
                if said["event"] == "received" and said["operation"] == FETCH:
                    ends = {
                        i["path"]: i["status"] + (f":{i['reason']}" if i["status"] == "failed" else "")
                        for i in said["items"]
                    }
                    event("ended", items=ends, cancelled=said["cancelled"])
            case "fetch_failed":
                self.incoming.pop(said["operation"], None)
                event(
                    "ended",
                    items={},
                    declined=said["declined"],
                    cancelled=said["reason"] == "cancelled",
                    other_delivery=said["reason"] == "changed",
                )
            case "files":
                self.later(self.show(said["files"]))
            case "ended":
                ends = {i["path"]: i["end"] for i in said["items"]}
                event("ended", items=ends, declined=said.get("declined"), cancelled=bool(said.get("cancelled")))

    async def show(self, files):
        """Copies what the page keeps to where the kit looks."""
        for file in files:
            if file["name"] in self.shown:
                continue
            self.shown.add(file["name"])
            if file["folder"]:
                (self.inbox / file["path"]).mkdir(parents=True, exist_ok=True)
            else:
                self.put(file["path"], await self.peer.read(file["name"]))

    async def take(self, download):
        try:
            data = Path(await download.path()).read_bytes()
        except Exception:
            return  # it failed, and the browser keeps nothing of it
        self.put(download.suggested_filename, data)

    def put(self, path, data):
        part, whole = self.home / "part", self.inbox / path
        part.write_bytes(data)
        # The page keeps names apart that are one place on this disk, such as `A` and `a/b`, and a
        # browser gives a second download of one name a number.
        n, taken = 1, lambda: any(p.is_file() for p in (whole, *whole.parents))
        while taken():
            n, whole = n + 1, self.inbox / str(n) / path
        whole.parent.mkdir(parents=True, exist_ok=True)
        os.replace(part, whole)

    async def answer(self, question, accept, paths=None):
        offer = self.offers.pop(question, None)
        if offer is None:
            return  # The sender withdrew its question.
        only = None
        if accept and paths is not None:
            only = [i["id"] for i in offer["items"] if i["path"] in paths]
        if accept:
            self.incoming[offer["operation"]] = offer["delivery"]
        await self.peer.answer(question, accept, only)

    async def send(self, peer_id, addresses, token, paths, pipe, delivery_id, labels, digests, relay):
        if pipe:
            raise Unsupported("a page only sends files, whose size it knows")
        if digests:
            raise Unsupported("the page gives no digests before it read a file")
        if any(Path(p).is_dir() for p in paths):
            raise Unsupported("the page only sends files")
        # The link leaves out a relay without encryption. The page then uses its own, the same one.
        link = links.write(rules.Link(peer_id, "push", [], [], token))
        await self.peer.send(link, paths, delivery_id or SENT, labels)

    async def fetch(self, peer_id, addresses, token, delivery_id, relay):
        link = links.write(rules.Link(peer_id, "pull", [], [], token))
        await self.peer.call("fetch", link=link, operation=FETCH, delivery=delivery_id)

    def operation(self, delivery_id):
        # The kit names a delivery. The page scopes incoming controls to the
        # authenticated sender. Never pick between peers with the same ID.
        active = [key for key, delivery in self.incoming.items() if delivery == delivery_id]
        if len(active) > 1:
            raise Unsupported("selecting one of several senders needs the local operation ID")
        return active[0] if active else delivery_id or SENT

    async def cancel(self, delivery_id, item_ids):
        await self.peer.call("cancel", delivery=self.operation(delivery_id), ids=item_ids)

    async def pause(self, delivery_id, item_ids):
        await self.peer.call("pause", delivery=self.operation(delivery_id), ids=item_ids)

    async def unfinished(self):
        return await self.peer.call("unfinished")

    async def forget(self):
        if self.downloads:
            raise Unsupported("downloads have no durable delivery records")
        # Leave the page to release its storage locks, staying on the same origin.
        page, before = self.peer.page, self.peer.id
        opfs = urljoin(self.peer.url, "/opfs.js")
        async with asyncio.timeout(30):
            await page.goto(opfs)
            if not await page.evaluate(FORGET, opfs):
                raise RuntimeError("the page had no delivery records to forget")
            self.peer.events.clear()
            await page.goto(self.peer.url)
            if not await self.peer.started() or not self.peer.ready["durable"] or self.peer.id != before:
                raise RuntimeError("the page did not come back with the same durable identity")

    async def vector(self, kind, input):
        if not self.vectors or kind not in {
            "link",
            "link_hints",
            "fingerprint",
            "route",
            "labels",
            "snapshot",
            "token",
            "proof",
        }:
            raise Unsupported(f"the page does not show how it computes a `{kind}`")
        # Vectors run before open(). Load the instrumented module without starting
        # a peer, so checking a public fixture never contacts a relay.
        with serve_site(self.site) as server:
            try:
                async with async_playwright() as playwright:
                    engine = playwright.firefox if self.firefox else playwright.chromium
                    browser = await engine.launch()
                    page = await browser.new_page()
                    await page.goto(f"http://127.0.0.1:{server.server_port}/peerdrop_web.js")
                    answer = await page.evaluate(
                        """async ([kind, input]) => {
                            const wasm = await import("./peerdrop_web.js");
                            await wasm.default({module_or_path: "./peerdrop_web_bg.wasm"});
                            return wasm.kit_vector(kind, input);
                        }""",
                        [kind, json.dumps(input)],
                    )
                    await browser.close()
                    return json.loads(answer)
            finally:
                server.shutdown()

    async def crash(self):
        if not hasattr(self, "peer"):
            return
        # A renderer can outlive Chromium and forget a stranger's pages on disconnect.
        try:
            for worker in self.peer.page.workers:
                await worker.evaluate("() => self.close()")
        finally:
            if not self.firefox:
                self.peer.kill()


if __name__ == "__main__":
    if {"-h", "--help"} & set(sys.argv[1:]):
        sys.exit(print(__doc__))
    flags = sys.argv[2:]
    asyncio.run(serve(Adapter(sys.argv[1], "--downloads" in flags, "--vectors" in flags, "--firefox" in flags)))
