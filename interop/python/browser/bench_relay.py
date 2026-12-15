"""What the web page costs today, on one machine: its bundle, its start, and the time and speed of
files from a native peer of the library to it over a relay on 127.0.0.1. It is the baseline of
#18 (docs/benchmarks/browser-direct.md). Loopback only: no network is measured.

    uv run --frozen python -m browser.bench_relay SITE WEB_TOOL [--mib 64] [--runs 3] [--downloads]

SITE and WEB_TOOL are what `python scripts/check.py` builds (target/web, the example `web`),
Prints one JSON object.
"""

import argparse
import asyncio
import gzip
import json
import os
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

from peerdrop_kit.browser import WebPeer
from playwright.async_api import async_playwright


def bundle(site: Path) -> dict:
    files = {
        p.relative_to(site).as_posix(): p.read_bytes()
        for p in sorted(site.rglob("*"))
        if p.is_file()
    }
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


async def main(args):
    folder = Path(tempfile.mkdtemp(prefix="bench-relay-"))
    result = {
        "note": "loopback only: browser, relay and sender on 127.0.0.1",
        "bundle": bundle(args.site),
    }
    relaying = subprocess.Popen(
        [args.tool, "relay"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    )
    relay = relaying.stdout.readline().strip()
    try:
        async with async_playwright() as playwright:
            peer = WebPeer(playwright.chromium, args.site, folder / "peer")
            start = time.perf_counter()
            more = {"storage": "downloads"} if args.downloads else {}
            assert await peer.open(relay=relay, **more), peer.ready
            result["browser_start_to_ready_s"] = round(time.perf_counter() - start, 3)
            result["storage"] = "opfs" if peer.ready["durable"] else "downloads"
            loads = []
            for _ in range(args.runs):
                start = time.perf_counter()
                assert await peer.load()
                loads.append(time.perf_counter() - start)
            result["reload_to_ready_s"] = sorted(round(s, 3) for s in loads)

            async def sent(path) -> tuple[dict, float]:
                """Sends `path`, and the person in the page takes it. The seconds from the click on."""
                sending = asyncio.ensure_future(
                    asyncio.to_thread(
                        run, [args.tool, "send", relay, peer.id, str(path)]
                    )
                )
                asked = await peer.until(lambda e: e["event"] == "asked", 60)
                peer.events.remove(asked)
                await peer.answer(asked["question"], True)
                clicked = time.perf_counter()
                said, ended = await sending
                assert said["arrived"], said
                return said, ended - clicked

            tiny = folder / "tiny.txt"
            tiny.write_text("x")
            steps = [(await sent(tiny))[0] for _ in range(args.runs)]
            for step in ("online_s", "connect_s", "hello_s"):
                result[step] = sorted(round(s[step], 4) for s in steps)

            big = folder / "big.bin"
            big.write_bytes(os.urandom(args.mib << 20))
            speeds = [
                big.stat().st_size / (await sent(big))[1] for _ in range(args.runs)
            ]
            result["send_mib"] = args.mib
            result["send_mb_per_s"] = sorted(round(s / 1e6, 1) for s in speeds)
            result["send_mb_per_s_median"] = round(statistics.median(speeds) / 1e6, 1)

            # The control: the same relay and bytes, between two native endpoints.
            control = []
            for _ in range(args.runs):
                said, _ = await asyncio.to_thread(
                    run, [args.tool, "relay-speed", relay, str(args.mib)]
                )
                control.append(said["bytes"] / said["seconds"])
            result["native_relay_mb_per_s"] = sorted(round(s / 1e6, 1) for s in control)
            await peer.close()
    finally:
        relaying.stdin.close()
        relaying.wait()
    print(json.dumps(result, indent=1))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("site", type=Path)
    parser.add_argument("tool")
    parser.add_argument("--mib", type=int, default=64)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument(
        "--downloads", action="store_true", help="the page without storage of its own"
    )
    asyncio.run(main(parser.parse_args()))
