"""Run one job with a child on private stdio. Requires a built peerdrop CLI."""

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
                await asyncio.wait_for(process.wait(), timeout=50)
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


async def hello(process):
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
    return ready["operations"]


async def begin(process, op, job, **fields):
    if op not in await hello(process):
        raise ValueError
    await write(process, op=op, job=job, **fields)
    first = await event(process)
    if first.get("event") != "started" or first.get("job") != job or first.get("attempt") != fields.get("attempt", 1):
        raise ValueError
    if first.get("delivery") != fields.get("delivery"):
        raise ValueError
    return first


async def stop(process, job, action):
    """Request a stop. The next ended event still decides what actually happened."""
    if action not in ("pause", "cancel"):
        raise ValueError
    await write(process, op=action, job=job)


async def shutdown(process):
    await write(process, op="shutdown")
    if await event(process) != {"event": "stopped"} or await process.wait():
        raise ValueError
    if await process.stdout.read(1) or await process.stderr.read(1):
        raise ValueError


async def run(env, op, *, job="j1", decide=None, observe=None, **fields):
    """Open a new child for each operation, including reconciliation in the same home."""
    async with child(env) as process:
        trace = [await begin(process, op, job, **fields)]
        offer = selected = None
        accepted = False
        committed = []
        while len(trace) < 64:
            frame = await event(process)
            if frame.get("job") != job:
                raise ValueError
            trace.append(frame)
            kind = frame["event"]
            if kind == "ended":
                if frame["outcome"] == "arrived" and op not in ("check", "retry"):
                    raise ValueError
                if frame["outcome"] in ("saved", "received") and op in ("send", "fetch"):
                    if trace[1]["event"] != "running":
                        raise ValueError
                if op == "receive" and frame["outcome"] in ("saved", "received"):
                    if not accepted or (frame["outcome"] == "saved" and committed != selected):
                        raise ValueError
                if op == "receive" and frame["outcome"] == "declined":
                    if not offer or selected or frame.get("prompt") != offer["prompt"]:
                        raise ValueError
                await shutdown(process)
                return trace
            if kind == "offered" and op == "receive" and trace[-2]["event"] == "listening":
                offer = frame
                selected = await decide(offer) if decide else None
                if selected and (not isinstance(selected, list) or not set(selected) <= set(offer["items"])):
                    raise ValueError
                choice = {"accept": bool(selected)}
                if selected:
                    choice["selected"] = selected
                await write(process, op="consent", job=job, prompt=offer["prompt"], **choice)
            elif kind == "accepted" and offer and selected and trace[-2] is offer:
                if frame.get("prompt") != offer["prompt"] or frame.get("selected") != selected:
                    raise ValueError
                accepted = True
            elif (
                kind == "committed"
                and accepted
                and selected
                and frame["item"] in selected
                and frame["item"] not in committed
            ):
                committed.append(frame["item"])
            elif (
                (kind == "listening" and op == "receive" and len(trace) == 2)
                or (kind == "peer" and op == "discover")
                or (kind == "running" and op in ("send", "fetch", "retry") and len(trace) == 2)
            ):
                if observe:
                    await observe(frame)
            else:
                raise ValueError
        raise ValueError


async def start(process):
    await hello(process)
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
        await shutdown(process)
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
