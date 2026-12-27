"""Send files between this computer and a browser on it, straight over WebRTC. An experiment
(docs/protocol/extensions/rtc-binding.md).

    uv run python rtc.py receive --into inbox
    uv run python rtc.py send FILE...

Open the address that it prints. This program also asks before it takes files. Another device's browser only runs
the page over https: put a proxy with a certificate in front of the port, and name its address with `--origin`.
"""

import argparse
import asyncio
import json
import sys
import threading
from concurrent.futures import TimeoutError as Late
from functools import partial
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from peerdrop_py.bindings import Gone, rtc
from peerdrop_py.peer import Peer, Store
from peerdrop_py.v2.identity import fingerprint
from peerdrop_py.v2.link import Link
from peerdrop_py.v2.send import push

WEB = Path(__file__).resolve().parents[1]
KINDS = {".html": "text/html; charset=utf-8", ".js": "text/javascript", ".css": "text/css"}
PAGES = {f"/{path.name}": path for path in (WEB / "rtc").iterdir() if path.suffix in KINDS}
PAGES |= {"/": WEB / "rtc/index.html", "/page.css": WEB / "web/peer/page.css"}
HEADERS = {
    "content-security-policy": "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; "
    "base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
    "x-content-type-options": "nosniff",
    "referrer-policy": "no-referrer",
    "cache-control": "no-store",
}


class Desk:
    """Carries the codes between the page and the peer. It is not trusted with more: the codes are signed."""

    def __init__(self, paths):
        self.paths = paths
        self.peer: Peer
        self.answer: asyncio.Future[str] | None = None

    async def _signal(self, _, code):
        self.code.set_result(code)
        assert self.answer
        async with asyncio.timeout(rtc.CONNECT):
            return await self.answer

    async def post(self, path: str, body: str) -> str:
        if path == "/offer" and not self.paths:
            return await self.peer.endpoint.answer(body)
        if path == "/start" and self.paths:
            if self.answer and not self.answer.done():
                self.answer.cancel()  # the page was loaded again
            loop = asyncio.get_running_loop()
            self.code, self.answer = loop.create_future(), loop.create_future()
            self.sending = asyncio.create_task(self._send(body))
            return await self.code
        if path == "/answer" and self.answer and not self.answer.done():
            self.answer.set_result(body)
            return ""
        raise rtc.BadCode("nothing waits for this")

    async def _send(self, to):
        out = await push(self.peer, Link(to, "push", [], [], None), self.paths)
        say({"event": "done", **out})


class Page(BaseHTTPRequestHandler):
    def __init__(self, desk: Desk, loop, origins, *args):
        self.desk, self.loop, self.origins = desk, loop, origins
        super().__init__(*args)

    def _reply(self, status, kind, body: bytes):
        self.send_response(status)
        for name, value in {**HEADERS, "content-type": kind, "content-length": str(len(body))}.items():
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        path = self.path.partition("?")[0]
        if path == "/peer.json":
            about = {"id": self.desk.peer.id, "sends": bool(self.desk.paths)}
            self._reply(200, "application/json", json.dumps(about).encode())
        elif path in PAGES:
            self._reply(200, KINDS[PAGES[path].suffix], PAGES[path].read_bytes())
        else:
            self._reply(404, "text/plain", b"not here")

    def do_POST(self):
        # Other websites can send requests to this address too, but not under its name.
        if self.headers.get("origin") not in self.origins:
            return self._reply(403, "text/plain", b"another website asked")
        length = self.headers.get("content-length", "")
        if not length.isdecimal() or int(length) > rtc.LONGEST:
            return self._reply(413, "text/plain", b"too long")
        body = self.rfile.read(int(length)).decode("utf-8", "replace")
        waiting = asyncio.run_coroutine_threadsafe(self.desk.post(self.path, body), self.loop)
        try:
            self._reply(200, "text/plain", waiting.result(20).encode())
        except (rtc.BadCode, Gone, Late) as e:
            waiting.cancel()
            self._reply(400, "text/plain", (str(e) or "nothing happened in time").encode())

    def log_message(self, format, *args):
        pass


def say(event):
    print(json.dumps(event), flush=True)


async def ask(offer) -> bool:
    """The person at this terminal. JSON shows control characters in a name as what they are."""
    say({"event": "asked", "files": [{"path": i["path"], "size": i.get("size")} for i in offer["items"]]})
    return (await asyncio.to_thread(input, "Save these files? [y/N] ")).strip().lower() in ("y", "yes")


def arguments():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--home", type=Path, default=Path("~/.peerdrop-py-rtc").expanduser())
    p.add_argument("--port", type=int, default=0)
    p.add_argument("--origin", action="append", default=[], help="another address of the page, such as https://name")
    commands = p.add_subparsers(dest="command", required=True)
    receive = commands.add_parser("receive")
    receive.add_argument("--into", type=Path, required=True)
    receive.add_argument("--yes", action="store_true", help="save without a question")
    commands.add_parser("send").add_argument("paths", nargs="+", type=Path)
    return p.parse_args()


async def run(args):
    desk = Desk(getattr(args, "paths", None))
    if missing := [str(p) for p in desk.paths or () if not p.exists()]:
        raise FileNotFoundError(f"no such file: {', '.join(missing)}")
    store = Store(args.home)
    endpoint = rtc.Endpoint(store.secret_key(), desk._signal)
    peer = desk.peer = Peer(endpoint, store, say)
    origins = set(args.origin)
    server = ThreadingHTTPServer(("127.0.0.1", args.port), partial(Page, desk, asyncio.get_running_loop(), origins))
    origins |= {f"http://{host}:{server.server_port}" for host in ("127.0.0.1", "localhost")}
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        if not desk.paths:
            args.into.mkdir(parents=True, exist_ok=True)
            peer.inbox = args.into

            async def yes(_):
                return True

            peer.ask = yes if args.yes else ask
        address = f"http://localhost:{server.server_port}/"
        say({"event": "listening", "open": address, "fingerprint": fingerprint(peer.id)})
        await peer.serve()
    finally:
        server.shutdown()
        await endpoint.close()


if __name__ == "__main__":
    try:
        asyncio.run(run(arguments()))
    except KeyboardInterrupt:
        sys.exit(130)
    except OSError as e:
        sys.exit(str(e))
