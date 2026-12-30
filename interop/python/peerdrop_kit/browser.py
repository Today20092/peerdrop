"""The PeerDrop web page in a real browser, for its tests and for the kit's adapter.

`cargo run -p peerdrop-web --example web -- bundle ...` makes the folder `site`.
"""

import asyncio
import base64
import os
import signal
import socketserver
import threading
from contextlib import suppress
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlencode, urljoin

from peerdrop_py.v2 import link as links
from playwright.async_api import Error as PlaywrightError
from playwright.async_api import Page

CLICK_MS = 5000

# Each thing that the peer says, also what it said before the page was ready.
LISTEN = 'addEventListener("peerdrop", ({ detail }) => heard(detail));'
# Lets the address set the page's test settings (interop/web/peer/page.js). No address can.
TEST_MODE = "window.peerdropTest = true;"
CALL = '([what, more]) => import("./page.js").then(({ call }) => call(what, more))'
READ = """async (name) => {
  const { call } = await import("./page.js");
  const bytes = new Uint8Array(await (await call("file", { name })).arrayBuffer());
  let text = "";
  for (let at = 0; at < bytes.length; at += 8192) text += String.fromCharCode(...bytes.subarray(at, at + 8192));
  return btoa(text);
}"""
SEND = """async ([link, delivery, named]) => {
  const { call } = await import("./page.js");
  const files = [...document.getElementById("chosen").files].map((file) => ({ path: file.name, file }));
  return call("send", { link, files, delivery, named });
}"""


# Only a dedicated worker can open the page's storage.
EDIT_STORAGE = """async ([opfs, edit, args]) => {
  const code = `import { Opfs } from ${JSON.stringify(opfs)};
    const store = await Opfs.start(() => {}, () => {});
    postMessage((${edit})(store, ${JSON.stringify(args)}));`;
  const url = URL.createObjectURL(new Blob([code], { type: "text/javascript" }));
  const worker = new Worker(url, { type: "module" });
  try {
    return await new Promise((resolve, reject) => {
      worker.onmessage = ({ data }) => resolve(data);
      worker.onerror = () => reject(new Error("could not edit the browser test records"));
    });
  } finally {
    worker.terminate(); // which lets go of the storage for the page
    URL.revokeObjectURL(url);
  }
}"""


class Site(SimpleHTTPRequestHandler):
    extensions_map = {**SimpleHTTPRequestHandler.extensions_map, ".js": "text/javascript", ".wasm": "application/wasm"}

    def end_headers(self):
        self.send_header("cache-control", "no-cache")
        super().end_headers()

    def log_message(self, format, *args):
        pass


class LocalServer(ThreadingHTTPServer):
    """Without the reverse lookup of its own address, which nothing here needs. On GitHub's Macs it took
    35 s in each new process."""

    def server_bind(self):
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = "localhost", self.server_address[1]


def serve(site, port=0) -> ThreadingHTTPServer:
    if not (Path(site) / "peerdrop_web.js").exists():
        raise FileNotFoundError(
            f"{site} does not hold the web page; crates/peerdrop-web/examples/web.rs says how to make it"
        )
    server = LocalServer(("127.0.0.1", port), partial(Site, directory=str(site)))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


class WebPeer:
    """One tab with the page. Its storage belongs to the folder `home`, and outlasts the browser."""

    page: Page  # set in `open`

    def __init__(self, kind, site, home, heard=lambda said: None):
        self.kind, self.home, self.events, self._heard = kind, Path(home), [], heard
        self.home.mkdir(parents=True, exist_ok=True)
        port = self.home / "port"  # a browser keeps storage by the address, port included
        self.server = serve(site, int(port.read_text()) if port.exists() else 0)
        port.write_text(str(self.server.server_port))
        self.context = self.pid = None
        self.mouse = asyncio.Lock()  # a person has one, and two clicks at once miss

    async def open(self, **parameters):
        """Starts the browser and waits until the page can be reached. False if it can't start."""
        for attempt in range(20):  # a browser that was killed may still hold its folder
            try:
                context = await self.kind.launch_persistent_context(str(self.home / "browser"), accept_downloads=True)
                break
            except Exception:
                if attempt == 19:
                    raise
                await asyncio.sleep(0.25)
        self.context, self.page = context, context.pages[0]
        if self.kind.name == "chromium":
            assert context.browser  # Playwright gives one to a persistent context too
            session = await context.browser.new_browser_cdp_session()
            processes = (await session.send("SystemInfo.getProcessInfo"))["processInfo"]
            (self.pid,) = [p["id"] for p in processes if p["type"] == "browser"]
        await context.expose_binding("heard", self._said)
        await context.add_init_script(LISTEN + TEST_MODE)
        self.url = f"http://127.0.0.1:{self.server.server_port}/?{urlencode(parameters)}"
        return await self.load()

    def _said(self, source, said):
        if source["page"] == self.page:
            self.events.append(said)
        self._heard(said)

    async def load(self):
        self.events.clear()
        self.page.on("dialog", lambda dialog: asyncio.ensure_future(dialog.accept()))
        await self.page.goto(self.url)
        return await self.started()

    async def started(self) -> bool:
        said = await self.until(lambda e: e["event"] in ("ready", "stopped"), 60)
        self.ready = said
        if said["event"] == "ready":
            self.id = links.parse(await self.page.input_value("#link")).peer
        return said["event"] == "ready"

    async def until(self, wanted, seconds=20):
        """The first event that is `wanted`, also one from before."""
        async with asyncio.timeout(seconds):
            while True:
                for said in list(self.events):
                    if wanted(said):
                        return said
                await asyncio.sleep(0.02)

    async def edit_storage(self, edit, args=None):
        """Run a test fixture on the page's records with the peer stopped, then reopen the same peer."""
        before = self.id
        opfs = urljoin(self.url, "/opfs.js")
        async with asyncio.timeout(30):
            # Release the storage locks without leaving the origin.
            await self.page.goto(opfs)
            result = await self.page.evaluate(EDIT_STORAGE, [opfs, edit, args])
            self.events.clear()
            await self.page.goto(self.url)
            if not await self.started() or not self.ready["durable"] or self.id != before:
                raise RuntimeError("the page did not come back with the same durable identity")
            return result

    async def call(self, what, **more):
        return await self.page.evaluate(CALL, [what, more])

    async def files(self) -> dict:
        """What it keeps: the bytes of each file, and None for a folder."""
        kept = await self.call("files")
        return {f["path"]: None if f["folder"] else await self.read(f["name"]) for f in kept}

    async def read(self, name) -> bytes:
        return base64.b64decode(await self.page.evaluate(READ, name))

    async def send(self, link, paths, delivery, named=True):
        await self.page.set_input_files("#chosen", paths)
        await self.page.evaluate(SEND, [link, delivery, named])

    async def answer(self, question, accept=True, only=None):
        """Clicks, as the person would. `only`: the ids of what they want."""
        card = self.page.locator(f"#question-{question}")
        async with self.mouse:
            try:
                if only is not None:
                    for box in await card.get_by_role("checkbox").all():
                        await box.set_checked(await box.input_value() in only, timeout=CLICK_MS)
                await card.get_by_role("button", name="Receive" if accept else "Decline").click(timeout=CLICK_MS)
            except PlaywrightError:
                if await card.count():
                    raise
                # The sender gave up, so there is nothing left to answer.

    def kill(self):
        """Ends the browser at once, as a crash would."""
        if self.pid:
            with suppress(OSError):
                os.kill(self.pid, getattr(signal, "SIGKILL", signal.SIGTERM))

    async def close(self):
        if self.context:
            await self.context.close()
        self.server.shutdown()
        self.server.server_close()
