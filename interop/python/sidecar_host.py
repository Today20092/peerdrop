"""Run the generated transfer with a child on private stdio. Requires a built peerdrop CLI."""

import argparse
import asyncio
import json
import sys
from contextlib import asynccontextmanager
from pathlib import Path

MAX_FRAME = 1024


@asynccontextmanager
async def child(env=None):
    process = await asyncio.create_subprocess_exec(
        sys.executable, Path(__file__).with_name("sidecar.py"),
        env=env, stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE, limit=MAX_FRAME,
    )  # fmt: skip
    try:
        async with asyncio.timeout(60):
            yield process
    finally:
        if process.returncode is None and process.stdin is not None:
            process.stdin.close()
            try:
                await asyncio.wait_for(process.wait(), timeout=5)
            except TimeoutError:
                process.kill()
                await process.wait()


async def write(process, **message):
    data = json.dumps(message, separators=(",", ":")).encode() + b"\n"
    if len(data) > MAX_FRAME:
        raise ValueError
    process.stdin.write(data)
    await process.stdin.drain()


async def event(process):
    line = await process.stdout.readline()
    if not line.endswith(b"\n") or len(line) > MAX_FRAME:
        raise ValueError
    frame = json.loads(line)
    if not isinstance(frame, dict) or "event" not in frame:
        raise ValueError
    return frame


async def start(process):
    await write(process, op="hello", v=1)
    ready = await event(process)
    if not (
        ready["event"] == "ready"
        and ready["app"] == "peerdrop-app/1"
        and type(ready["v"]) is int
        and ready["v"] == 1
        and ready["max_frame"] == MAX_FRAME
        and ready["max_pending"] == 1
        and {"send_sample", "consent", "cancel", "shutdown"} <= set(ready["operations"])
    ):
        raise ValueError
    await write(process, op="send_sample", job="j1")
    first, offer = await event(process), await event(process)
    if first["event"] != "started" or first["job"] != "j1" or first["attempt"] != 1:
        raise ValueError
    if first.get("peer") != "peer-a" or first.get("delivery") != "d1":
        raise ValueError
    if not isinstance(offer.get("prompt"), str) or not offer["prompt"]:
        raise ValueError
    if offer["event"] != "offered" or offer["job"] != "j1" or offer["items"] != ["a"] or offer["bytes"] != 4096:
        raise ValueError
    return first, offer


async def replies(process, choice, prompt):
    """The child may add fields. It cannot omit a decision, a commit or the sole final outcome."""
    expected = {
        "accept": [
            {"event": "accepted", "prompt": prompt, "selected": ["a"]},
            {"event": "committed", "item": "a"},
            {"event": "ended", "outcome": "saved"},
        ],
        "decline": [{"event": "ended", "outcome": "declined", "reason": "user_declined", "prompt": prompt}],
        "cancel": [{"event": "cancel_requested"}, {"event": "ended", "outcome": "cancelled"}],
    }
    events = []
    for fields in expected[choice]:
        frame = await event(process)
        if frame.get("job") != "j1" or not fields.items() <= frame.items():
            raise ValueError
        events.append(frame)
    return events


async def demo(choice, env=None):
    async with child(env) as process:
        first, offer = await start(process)
        if choice == "cancel":
            await write(process, op="cancel", job="j1")
        else:
            await write(process, op="consent", job="j1", prompt=offer["prompt"], accept=choice == "accept")
        trace = [first, offer, *await replies(process, choice, offer["prompt"])]
        await write(process, op="shutdown")
        if (await event(process)) != {"event": "stopped"} or await process.wait():
            raise ValueError
        if await process.stdout.read(1) or await process.stderr.read(1):
            raise ValueError
        return trace


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("choice", choices=("accept", "decline", "cancel"))
    args = parser.parse_args()
    try:
        events = asyncio.run(demo(args.choice))
    except (KeyError, ValueError, TimeoutError, OSError):
        sys.exit("sample did not finish as requested")
    print(json.dumps({"outcome": events[-1]["outcome"]}))
