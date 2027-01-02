"""Tries the page of the WebRTC trial in Playwright's own Chromium (README.md). Generated files only.

uv run --project interop/python python interop/webrtc-trial/trial.py SITE TOOL refusals
uv run --project interop/python python interop/webrtc-trial/trial.py SITE TOOL measure \\
    --bind IP --relay NAME=URL [--relay NAME=URL]... [--pairs page-page,page-native,native-page] --out FILE

`refusals` never starts WebRTC: the page's RTCPeerConnection is replaced by one that fails the check.
`measure` does, and the browser then listens on the real addresses of this computer.
"""

import argparse
import asyncio
import hashlib
import json
import statistics
import sys
import tempfile
import time
import uuid
from contextlib import asynccontextmanager
from pathlib import Path
from urllib.parse import urlparse

from playwright.async_api import async_playwright, expect

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from peerdrop_kit.browser import WebPeer
from peerdrop_py.v2 import link as links

FORBIDDEN = """() => {
  window.made = 0;
  window.RTCPeerConnection = class { constructor() { window.made += 1; throw new Error("WebRTC must not start"); } };
}"""
DIGEST = """async (name) => {
  const { call } = await import("./page.js");
  const bytes = await (await call("file", { name })).arrayBuffer();
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
  return [...digest].map((b) => b.toString(16).padStart(2, "0")).join("");
}"""
MIB = 1 << 20


class Counter:
    """Stands in front of a relay and counts every byte of both directions."""

    def __init__(self, url):
        self.to, self.bytes = urlparse(url), 0

    async def _copy(self, reader, writer):
        try:
            while data := await reader.read(1 << 16):
                self.bytes += len(data)
                writer.write(data)
                await writer.drain()
        except ConnectionError:
            pass
        finally:
            writer.close()

    async def _serve(self, reader, writer):
        up_reader, up_writer = await asyncio.open_connection(self.to.hostname, self.to.port)
        await asyncio.gather(self._copy(reader, up_writer), self._copy(up_reader, writer))

    async def start(self):
        self.server = await asyncio.start_server(self._serve, "127.0.0.1", 0)
        return f"http://127.0.0.1:{self.server.sockets[0].getsockname()[1]}/"


@asynccontextmanager
async def program(*args):
    process = await asyncio.create_subprocess_exec(*map(str, args), stdout=asyncio.subprocess.PIPE)
    try:
        yield process
    finally:
        if process.returncode is None:
            process.kill()
        await process.wait()


async def line(process):
    return (await process.stdout.readline()).decode().strip()


@asynccontextmanager
async def page(chromium, site, home, relay, script="", **more):
    peer = WebPeer(chromium, site, home)
    opening = asyncio.ensure_future(peer.open(relay=relay, **more))
    try:
        assert await opening, peer.ready
        if script:
            await peer.page.evaluate(script)
        await peer.page.wait_for_selector("#trial-direct")
        yield peer
    finally:
        await peer.close()


async def switch(peer, works=True):
    await peer.page.click("#trial-direct")
    await expect(peer.page.locator("#trial-note")).not_to_be_empty()
    assert await peer.page.is_checked("#trial-direct") == works, await peer.page.inner_text("#trial-note")


async def refusals(args, chromium, folder):
    small = folder / "small.bin"
    small.write_bytes(b"generated")
    async with program(args.tool, "relay") as relay:
        url = await line(relay)
        for route in ("direct_only", "private_only", "local_only"):
            async with page(chromium, args.site, folder / route, url, FORBIDDEN, route=route) as peer:
                about = await peer.page.inner_text("#trial-about")
                assert "sees this device’s network address" in about and "before" in about
                await switch(peer, works=False)
                assert "policy" in await peer.page.inner_text("#trial-note")
                assert await peer.page.evaluate("window.made") == 0
                print("ok: the page refuses", route)
        async with (
            page(chromium, args.site, folder / "on", url, FORBIDDEN) as on,
            page(chromium, args.site, folder / "off", url, FORBIDDEN) as off,
        ):
            await switch(on)
            await on.send(await off.page.input_value("#link"), [str(small)], str(uuid.uuid4()))
            ended = await on.until(lambda e: e["event"] == "ended", 30)
            assert "did not switch" in ended["error"], ended
            assert not [e for e in off.events if e["event"] == "asked"]
            assert [await p.page.evaluate("window.made") for p in (on, off)] == [0, 0]
            print("ok: nothing starts unless both switched it on")
            # The same two pages without the switch: the relay still works as before.
            await on.page.click("#trial-direct")
            await expect(on.page.locator("#trial-note")).to_be_empty()
            on.events.clear()
            await on.send(await off.page.input_value("#link"), [str(small)], str(uuid.uuid4()))
            asked = await off.until(lambda e: e["event"] == "asked", 30)
            await off.answer(asked["question"])
            ended = await on.until(lambda e: e["event"] == "ended", 30)
            assert ended["items"][0]["end"] == "saved", ended
            print("ok: the relay works as before with the switch off")
        # A native peer with another policy refuses the page, and the page then gathers nothing.
        for route in ("direct_only", "private_only"):
            async with page(chromium, args.site, folder / f"native-{route}", url, FORBIDDEN) as peer:
                await switch(peer)
                to = folder / f"to-{route}"
                async with program(
                    args.tool, "receive", url, peer.id, to, "--bind", "127.0.0.1", "--route", route
                ) as n:
                    await peer.send(
                        links.write(links.Link(await line(n), "push", [], [], None)), [str(small)], str(uuid.uuid4())
                    )
                    ended = await peer.until(lambda e: e["event"] == "ended", 30)
                assert "policy" in ended["error"], ended
                assert await peer.page.evaluate("window.made") == 0
                print("ok: a native peer refuses the page under", route)


class Bench:
    def __init__(self, args, chromium, folder):
        self.args, self.chromium, self.folder = args, chromium, folder

    def file(self, size):
        path = self.folder / f"{size}.bin"
        if not path.exists():
            path.write_bytes(b"".join(hashlib.shake_256(str(i).encode()).digest(MIB) for i in range(size // MIB or 1)))
        return path

    async def once(self, pair, pages, relay, direct, path):
        """One transfer. How long until the person could answer, and from the yes until all was saved."""
        a, b = pages
        for peer in pages:
            peer.events.clear()
        binds = ["--bind", self.args.bind] if direct else []
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        start = time.perf_counter()
        if pair == "page-native":
            to = self.folder / uuid.uuid4().hex
            async with program(self.args.tool, "receive", relay, a.id, to, *binds) as native:
                peer = await line(native)
                start = time.perf_counter()
                await a.send(links.write(links.Link(peer, "push", [], [], None)), [str(path)], str(uuid.uuid4()))
                said = json.loads(await asyncio.wait_for(line(native), 600) or "{}")
            assert said.get("saved") and said["paths"] == ["custom" if direct else "relay"], said
            assert hashlib.sha256((to / "inbox" / path.name).read_bytes()).hexdigest() == digest
            # Includes the 6 s in which a native peer looks for a stranger on its network.
            return {"all_s": time.perf_counter() - start, "transfer_s": said["receive_s"]}
        if pair == "native-page":
            async with program(self.args.tool, "send", relay, b.id, path, *binds) as native:
                out = await self.taken(b, path, digest, start)
                said = json.loads(await asyncio.wait_for(line(native), 60) or "{}")
            assert said.get("arrived") and said["paths"] == ["custom" if direct else "relay"], said
            return {**out, "connect_s": said["connect_s"]}
        await a.send(await b.page.input_value("#link"), [str(path)], str(uuid.uuid4()))
        return await self.taken(b, path, digest, start)

    async def taken(self, page, path, digest, start):
        asked = await page.until(lambda e: e["event"] == "asked", 45)
        question = time.perf_counter() - start
        await page.answer(asked["question"])
        yes = time.perf_counter()
        received = await page.until(lambda e: e["event"] == "received", 600)
        seconds = time.perf_counter() - yes
        kept = [f for f in await page.call("files") if f["path"] == path.name]
        assert kept, received
        assert await page.page.evaluate(DIGEST, kept[-1]["name"]) == digest
        await page.call("remove", name=kept[-1]["name"])
        return {"question_s": question, "transfer_s": seconds}

    async def way(self, pair, name, url, direct):
        """A connection count and a speed for one pair of peers by one way."""
        counter = Counter(url)
        relay = await counter.start() if direct else url
        home = self.folder / f"{pair}-{name}"
        out = {"pair": pair, "way": name, "connects": [], "speeds": []}
        async with (
            page(self.chromium, self.args.site, home / "a", relay) as a,
            page(self.chromium, self.args.site, home / "b", relay) as b,
        ):
            if direct:
                await switch(a)
                await switch(b)
            for kind, size, times in (
                ("connects", MIB, self.args.connects if direct else 1),
                ("speeds", self.args.mib * MIB, self.args.runs),
            ):
                for _ in range(times):
                    before = counter.bytes
                    try:
                        result = await self.once(pair, (a, b), relay, direct, self.file(size))
                        result["mb_per_s"] = round(size / 1e6 / result["transfer_s"], 2)
                    except Exception as error:  # a failure is a result here
                        result = {"failed": f"{type(error).__name__}: {error}"[:300]}
                    if direct:
                        result["relay_bytes"] = counter.bytes - before
                    out[kind].append(result)
        speeds = [s["mb_per_s"] for s in out["speeds"] if "mb_per_s" in s]
        good = sum("failed" not in c for c in out["connects"])
        out["summary"] = {
            "connected": f"{good}/{len(out['connects'])}",
            "median_mb_per_s": statistics.median(speeds) if speeds else None,
            "range": [min(speeds), max(speeds)] if speeds else None,
            "most_relay_bytes": max((r.get("relay_bytes", 0) for r in out["connects"] + out["speeds"]), default=0),
        }
        print(pair, name, json.dumps(out["summary"]), flush=True)
        return out


async def measure(args, chromium, folder):
    bench, results = Bench(args, chromium, folder), []
    ways = dict(relay.split("=", 1) for relay in args.relay)
    async with program(args.tool, "relay") as relay:
        url = await line(relay)
        for pair in args.pairs.split(","):
            # A, B, A would hide a slow moment of the computer better, but each way has its own pages.
            results.append(await bench.way(pair, "direct", url, direct=True))
            for name, other in ways.items():
                results.append(await bench.way(pair, name, other, direct=False))
            Path(args.out).write_text(json.dumps(results, indent=1))


async def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("site")
    parser.add_argument("tool")
    parser.add_argument("what", choices=["refusals", "measure"])
    parser.add_argument("--bind")
    parser.add_argument("--relay", action="append", default=[])
    parser.add_argument("--pairs", default="page-page,page-native,native-page")
    parser.add_argument("--connects", type=int, default=10)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--mib", type=int, default=64)
    parser.add_argument("--out", default="trial.json")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="webrtc-trial-", ignore_cleanup_errors=True) as folder:
        async with async_playwright() as p:
            await {"refusals": refusals, "measure": measure}[args.what](args, p.chromium, Path(folder))


asyncio.run(main())
