"""The web page that opens a link (§10.1), in a real browser: it takes the secret out of its own
address before the rest of it is read, and asks nobody else for anything."""

import base64
import hashlib
import json
import os
import re
import threading
from http.server import BaseHTTPRequestHandler
from pathlib import Path

import pytest
from peerdrop_kit.browser import LocalServer, serve
from peerdrop_py.v2 import link as links
from playwright.sync_api import Error as PlaywrightError
from playwright.sync_api import sync_playwright
from test_fixtures import FOLDER

PAGE = (Path(__file__).parents[2] / "web" / "receive.html").read_text("utf-8")
WRAPPED = json.loads((FOLDER / "links-v2.json").read_text("utf-8"))["wrapped"]
# Opens each address in a frame, looks while the page is still loading, lets the server send the
# rest with `/go`, and then puts another fragment into the address of the loaded page.
WATCH = """<!doctype html><iframe></iframe><script>
const frame = document.querySelector("iframe"), wait = (ms) => new Promise((r) => setTimeout(r, ms));
const look = () => {
  const { document: page, location, performance } = frame.contentWindow;
  const shown = (id) => !page.getElementById(id).hidden;
  return { address: location.href, opens: page.getElementById("open").getAttribute("href"),
    found: shown("found"), missing: shown("missing"),
    asked: performance.getEntriesByType("resource").map((e) => e.name) };
};
(async () => {
  const seen = [];
  for (const fragment of FRAGMENTS) {
    const before = frame.contentDocument;
    const loaded = new Promise((r) => (frame.onload = r));
    frame.src = "/receive?x=" + seen.length + "#" + fragment;
    let early = null;
    while (early === null) {
      await wait(20);
      const { location, document: page } = frame.contentWindow;
      // The page before has the same address, and may still be here.
      if (page !== before && location.pathname === "/receive" && page.querySelector("style, title"))
        early = { address: location.href, state: page.readyState };
    }
    await fetch("/go", { method: "POST" });
    await loaded;
    seen.push({ early, ...look() });
  }
  // The page listens since before this, so it hears of the change first.
  const changed = new Promise((r) => frame.contentWindow.addEventListener("hashchange", r));
  frame.contentWindow.location.hash = FRAGMENTS[0];
  await changed;
  seen.push(look());
  await fetch("/seen", { method: "POST", body: JSON.stringify(seen) });
})();
</script>"""


def test_the_page_is_served_without_a_name_lookup(tmp_path, monkeypatch):
    """The lookup waits for a name server that may not answer."""

    def lookup(*_):
        raise AssertionError("it looked its own name up")

    monkeypatch.setattr("socket.getfqdn", lookup)
    (tmp_path / "peerdrop_web.js").touch()
    server = serve(tmp_path)
    assert server.server_port == server.server_address[1]
    server.shutdown()
    server.server_close()


def test_the_page_names_every_script_and_style_it_runs():
    found = re.search(r'Content-Security-Policy" content="([^"]+)"', PAGE)
    assert found
    policy = found[1]
    for kind in ("script", "style"):
        (block,) = re.findall(rf"<{kind}[^>]*>(.*?)</{kind}>", PAGE, re.S)
        digest = base64.b64encode(hashlib.sha256(block.encode()).digest()).decode()
        assert f"{kind}-src 'sha256-{digest}';" in policy
    assert policy.startswith("default-src 'none';")
    assert not re.search(r"\b(src|srcset|action)=|https?://|@import|url\(", PAGE)


def test_the_transfer_page_allows_no_inline_or_outside_code():
    page = (Path(__file__).parents[2] / "web" / "peer" / "index.html").read_text("utf-8")
    found = re.search(r'Content-Security-Policy" content="([^"]+)"', page)
    assert found
    policy = {name: rest for name, *rest in (part.split() for part in found[1].split(";"))}
    connect = policy.pop("connect-src")  # The way to the relay. It cannot load code.
    assert {"'self'", "https:", "wss:"} <= set(connect) and "*" not in connect
    assert policy == {
        "default-src": ["'none'"],
        "script-src": ["'self'", "'wasm-unsafe-eval'"],
        "worker-src": ["'self'"],
        "style-src": ["'self'"],
        "img-src": ["data:"],
        "frame-src": ["'self'"],
        "base-uri": ["'none'"],
        "form-action": ["'none'"],
    }
    # The fragment is taken out of the address before anything else can read it.
    assert page.index("Content-Security-Policy") < page.index('src="invitation.js"') < page.index("stylesheet")
    assert not re.search(r"<script(?![^>]*src=)|\son\w+=|\sstyle=", page)


def test_a_page_opens_the_link_in_its_fragment():
    good = [case["page"].partition("#")[2] for case in WRAPPED]
    bad = ["", "%E0%A4%A", "javascript%3Aalert(1)", "peerdrop%3A%2F%2Fv1%2F" + "ab" * 32]
    watch = WATCH.replace("FRAGMENTS", json.dumps(good + bad))
    requests, seen, go, done = [], [], threading.Event(), threading.Event()

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            requests.append(self.requestline + str(self.headers))
            path = self.path.partition("?")[0]
            page = {"/": watch, "/receive": PAGE}.get(path)
            self.send_response(200 if page else 404)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()
            if page:
                head, end, body = page.partition("</head>")
                self.wfile.write((head + end).encode())
                self.wfile.flush()
                if body:
                    go.wait(60)  # the rest comes once the page was seen without it
                    go.clear()
                    self.wfile.write(body.encode())

        def do_POST(self):
            body = self.rfile.read(int(self.headers["Content-Length"]))
            self.send_response(204)
            self.end_headers()
            if self.path == "/go":
                return go.set()
            seen.extend(json.loads(body))
            done.set()

        def log_message(self, format, *args):
            pass

    server = LocalServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    home = f"http://127.0.0.1:{server.server_port}"
    try:
        with sync_playwright() as playwright:
            try:
                browser = playwright.chromium.launch()  # the headless shell can be installed on its own
            except PlaywrightError as error:
                if "Executable doesn't exist" not in str(error) or os.environ.get("CI"):
                    raise
                pytest.skip("no headless shell: uv run playwright install --only-shell chromium, in interop/python")
            browser.new_page().goto(home + "/", wait_until="commit")
            assert done.wait(60), "the page did not answer"
            browser.close()
    finally:
        server.shutdown()
        server.server_close()

    *loaded, again = seen
    for page in loaded:
        assert page["early"] == {"address": home + "/receive", "state": "loading"}
    for page in seen:
        assert page["address"] == home + "/receive"
        assert page["asked"] == []
        assert page["missing"] != page["found"]
    for case, page in zip([*WRAPPED, WRAPPED[0]], [*loaded[: len(good)], again], strict=True):
        assert page["found"] and page["opens"] == case["link"]
        assert links.write(links.parse(page["opens"]))
    for page in loaded[len(good) :]:
        assert page["missing"] and page["opens"] is None
    assert not [r for r in requests if "pdt_" in r or "peerdrop" in r]
