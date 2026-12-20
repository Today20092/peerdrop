"""What the web page costs today, on one machine: its bundle, its start, and the time and speed of
files from a native peer of the library to it over a relay on 127.0.0.1. It is the baseline of
#18 (docs/benchmarks/browser-direct.md). Loopback only: no network is measured.

    uv run --frozen python -m browser.bench_relay SITE WEB_TOOL [--mib 64] [--runs 5]
        [--storage opfs --storage downloads] [--profile]

SITE and WEB_TOOL are what `python scripts/check.py` builds (target/web, the example `web`).
Each storage gets a new browser and the same random bytes. `--profile` adds one more transfer per
storage under the CPU profiler of the page's worker, and says where its time went and how often
the page called its store. That transfer is slower, and is not among the timed ones.
Prints one JSON object.
"""

import argparse
import asyncio
import gzip
import hashlib
import json
import os
import statistics
import subprocess
import tempfile
import time
from collections import Counter
from pathlib import Path

from peerdrop_kit.browser import WebPeer
from playwright.async_api import async_playwright

# Browser functions that are a phase of their own, wherever they are called from.
NATIVE = {
    "send": "relay_websocket",
    **dict.fromkeys(("now", "setTimeout", "clearTimeout", "queueMicrotask"), "timers"),
}
# The worker's samples, by the innermost frame whose function or script names one of these.
PHASES = [
    ("store", ("opfs.js", "downloads.js")),
    ("hash", ("blake3", "bao_tree")),
    ("crypto", ("aes_", "gcm", "chacha", "poly1305", "ring[", "rustls", "ghash")),
    ("quic", ("noq", "quinn")),
    ("relay_websocket", ("websocket", "tungstenite", "iroh_relay")),
    ("peerdrop", ("peerdrop[",)),
    ("bindings", ("peerdrop_web.js", "wasm-to-js", "wasm_bindgen", "js_sys")),
]
# What the page's store does, by its function names in opfs.js and downloads.js.
CALLS = (
    "read",
    "write",
    "flush",
    "truncate",
    "size",
    "open",
    "keep",
    "clear",
    "change",
)
# The digest of a saved file, read in the page: it never crosses to Python.
DIGEST = """async (name) => {
  const { call } = await import("./page.js");
  const bytes = await (await call("file", { name })).arrayBuffer();
  return [...new Uint8Array(await crypto.subtle.digest("SHA-256", bytes))].map((b) => b.toString(16).padStart(2, "0")).join("");
}"""


def bundle(site: Path) -> dict:
    files = {p.relative_to(site).as_posix(): p.read_bytes() for p in sorted(site.rglob("*")) if p.is_file()}
    wasm = b"".join(b for name, b in files.items() if name.endswith(".wasm"))
    return {
        "files": {name: len(b) for name, b in files.items()},
        "wasm_bytes": len(wasm),
        "wasm_gzip_bytes": len(gzip.compress(wasm, 9)),
        "total_bytes": sum(len(b) for b in files.values()),
        "total_gzip_bytes": sum(len(gzip.compress(b, 9)) for b in files.values()),
    }


def run(command, **more) -> tuple[dict, float]:
    """What `command` printed as JSON, and the time at which it ended."""
    done = subprocess.run(command, capture_output=True, text=True, **more)
    ended = time.perf_counter()
    assert done.stdout.strip(), done.stderr
    return json.loads(done.stdout), ended


class Worker:
    """The DevTools protocol of the page's worker, through a session of the page."""

    def __init__(self, cdp):
        self.cdp, self.session, self.asked, self.waiting = cdp, None, 0, {}

    async def attach(self):
        found = asyncio.get_running_loop().create_future()

        def attached(e):
            if e["targetInfo"]["type"] == "worker" and not found.done():
                found.set_result(e["sessionId"])

        self.cdp.on("Target.attachedToTarget", attached)
        self.cdp.on("Target.receivedMessageFromTarget", self._heard)
        flat = {"autoAttach": True, "waitForDebuggerOnStart": False, "flatten": False}
        await self.cdp.send("Target.setAutoAttach", flat)
        self.session = await asyncio.wait_for(found, 10)

    def _heard(self, e):
        said = json.loads(e["message"])
        waiting = self.waiting.pop(said.get("id"), None)
        if waiting and not waiting.done():
            if "error" in said:
                waiting.set_exception(RuntimeError(said["error"]))
            else:
                waiting.set_result(said.get("result", {}))

    async def send(self, method, params=None):
        self.asked += 1
        answer = self.waiting[self.asked] = asyncio.get_running_loop().create_future()
        message = json.dumps({"id": self.asked, "method": method, "params": params or {}})
        await self.cdp.send(
            "Target.sendMessageToTarget",
            {"sessionId": self.session, "message": message},
        )
        return await asyncio.wait_for(answer, 60)


def phases(profile: dict) -> dict:
    """Milliseconds of the worker's samples in each phase, and the functions that took most."""
    nodes = {n["id"]: n for n in profile["nodes"]}
    parent = {c: n["id"] for n in profile["nodes"] for c in n.get("children", ())}
    took = Counter()
    for node, delta in zip(profile["samples"], profile["timeDeltas"][1:] + [0]):
        took[node] += delta / 1000

    def phase(node):
        name = nodes[node]["callFrame"]["functionName"]
        if name in ("(idle)", "(garbage collector)", "(program)"):
            return name.strip("()").replace(" ", "_")
        leaf = node
        while node is not None:
            frame = nodes[node]["callFrame"]
            script = Path(frame["url"]).name
            words = f"{frame['functionName']} {'' if script.endswith('.wasm') else script}"
            for kind, marks in PHASES:
                if any(mark in words for mark in marks):
                    # A browser call from the store is the store's, from elsewhere its own.
                    native = NATIVE.get(nodes[leaf]["callFrame"]["functionName"])
                    return native if native and kind != "store" else kind
            node = parent.get(node)
        native = NATIVE.get(nodes[leaf]["callFrame"]["functionName"])
        wasm = nodes[leaf]["callFrame"]["url"].endswith(".wasm")
        return native or ("other_wasm" if wasm else "other")

    by_phase, by_function = Counter(), Counter()
    for node, ms in took.items():
        by_phase[phase(node)] += ms
        frame = nodes[node]["callFrame"]
        by_function[f"{frame['functionName'] or '(anonymous)'} {Path(frame['url']).name}".strip()] += ms
    return {
        "ms": {k: round(v) for k, v in by_phase.most_common()},
        "top_functions_ms": {k: round(v) for k, v in by_function.most_common(25)},
    }


def calls(coverage: dict) -> dict:
    """How often the worker called each function of its store."""
    counted = Counter()
    for script in coverage["result"]:
        name = Path(script["url"]).name
        if name not in ("opfs.js", "downloads.js"):
            continue
        for function in script["functions"]:
            if function["functionName"] in CALLS:
                counted[f"{name}:{function['functionName']}"] += function["ranges"][0]["count"]
    return dict(sorted(counted.items()))


async def storage(playwright, args, kind, relay, folder, big, small, result):
    peer = WebPeer(playwright.chromium, args.site, folder / kind)
    start = time.perf_counter()
    more = {"storage": "downloads"} if kind == "downloads" else {}
    assert await peer.open(relay=relay, **more), peer.ready
    out: dict = {"browser_start_to_ready_s": round(time.perf_counter() - start, 3)}
    result[kind] = out
    assert ("opfs" if peer.ready["durable"] else "downloads") == kind, peer.ready
    loads = []
    for _ in range(args.runs):
        start = time.perf_counter()
        assert await peer.load()
        loads.append(time.perf_counter() - start)
    out["reload_to_ready_s"] = sorted(round(s, 3) for s in loads)
    expected = hashlib.sha256(big.read_bytes()).hexdigest()
    digests = []

    async def took(download):
        path = await download.path()
        digests.append(hashlib.sha256(Path(path).read_bytes()).hexdigest())
        await download.delete()

    pending = []
    peer.page.on("download", lambda d: pending.append(asyncio.ensure_future(took(d))))

    async def sent(path) -> tuple[dict, float]:
        """Sends `path`, and the person in the page takes it. The seconds from the click on."""
        sending = asyncio.ensure_future(asyncio.to_thread(run, [args.tool, "send", relay, peer.id, str(path)]))
        asked = await peer.until(lambda e: e["event"] == "asked", 60)
        peer.events.remove(asked)
        await peer.answer(asked["question"], True)
        clicked = time.perf_counter()
        said, ended = await sending
        assert said["arrived"], said
        if path == big and kind == "opfs":
            kept = [f for f in await peer.call("files") if f["path"] == big.name]
            digests.append(await peer.page.evaluate(DIGEST, kept[-1]["name"]))
            await peer.call("remove", name=kept[-1]["name"])  # each run starts with the same room
        return said, ended - clicked

    steps = [(await sent(small))[0] for _ in range(args.runs)]
    for step in ("online_s", "connect_s", "hello_s"):
        out[step] = sorted(round(s[step], 4) for s in steps)
    await asyncio.gather(*pending)
    pending.clear()
    digests.clear()  # only those of `big` count

    speeds = [big.stat().st_size / (await sent(big))[1] for _ in range(args.runs)]
    out["send_mb_per_s"] = sorted(round(s / 1e6, 1) for s in speeds)
    out["send_mb_per_s_median"] = round(statistics.median(speeds) / 1e6, 1)

    if args.profile:
        assert peer.context  # `open` made it
        cdp = await peer.context.new_cdp_session(peer.page)
        worker = Worker(cdp)
        await worker.attach()
        await worker.send("Profiler.enable")
        await worker.send("Profiler.setSamplingInterval", {"interval": 200})
        await worker.send("Profiler.startPreciseCoverage", {"callCount": True, "detailed": False})
        await worker.send("Profiler.start")
        _, seconds = await sent(big)
        profile = (await worker.send("Profiler.stop"))["profile"]
        coverage = await worker.send("Profiler.takePreciseCoverage")
        await worker.send("Profiler.stopPreciseCoverage")
        out["profiled"] = {
            "mb_per_s": round(big.stat().st_size / seconds / 1e6, 1),
            "seconds": round(seconds, 3),
            **phases(profile),
            "store_calls": calls(coverage),
        }
        await cdp.detach()

    await asyncio.gather(*pending)
    # Every timed (and profiled) transfer of `big` arrived whole.
    assert digests == [expected] * len(digests) and len(digests) >= args.runs, digests
    out["checked_digests"] = len(digests)
    # The wasm memory only grows, so its size is its peak.
    out["wasm_memory_bytes"] = await peer.call("memory")
    await peer.close()


async def main(args):
    folder = Path(tempfile.mkdtemp(prefix="bench-relay-"))
    result = {
        "note": "loopback only: browser, relay and sender on 127.0.0.1",
        "bundle": bundle(args.site),
        "send_mib": args.mib,
        "runs": args.runs,
    }
    small = folder / "tiny.txt"
    small.write_text("x")
    big = folder / "big.bin"
    big.write_bytes(os.urandom(args.mib << 20))
    relaying = None
    relay = args.relay
    if relay is None:
        relaying = subprocess.Popen([args.tool, "relay"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert relaying.stdin and relaying.stdout  # both are pipes
        relay = relaying.stdout.readline().strip()
    else:
        result["note"] = "a relay elsewhere: browser and sender on this machine"
    try:
        async with async_playwright() as playwright:
            for kind in args.storage or ["opfs", "downloads"]:
                await storage(playwright, args, kind, relay, folder, big, small, result)

            # The control: the same relay and bytes, between two native endpoints.
            control = []
            for _ in range(args.runs):
                said, _ = await asyncio.to_thread(run, [args.tool, "relay-speed", relay, str(args.mib)])
                control.append(said["bytes"] / said["seconds"])
            result["native_relay_mb_per_s"] = sorted(round(s / 1e6, 1) for s in control)
    finally:
        if relaying is not None and relaying.stdin:
            relaying.stdin.close()
            relaying.wait()
    print(json.dumps(result, indent=1))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("site", type=Path)
    parser.add_argument("tool")
    parser.add_argument("--mib", type=int, default=64)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument(
        "--storage",
        action="append",
        choices=["opfs", "downloads"],
        help="which store of the page; both if not given, OPFS first",
    )
    parser.add_argument("--relay", help="a relay that runs elsewhere, in place of one started here")
    parser.add_argument("--profile", action="store_true", help="one more transfer under the profiler")
    asyncio.run(main(parser.parse_args()))
