"""What an adapter written in Python needs. docs/protocol/conformance.md has the messages.

An adapter in another language needs none of this: it reads JSON lines on stdin and writes JSON
lines on stdout.
"""

import asyncio
import inspect
import json
import os
import sys
import threading
from contextlib import suppress


class Unsupported(Exception):
    """The peer cannot do this, or gives no view of it."""


def event(name, **more):
    print(json.dumps({"event": name, **more}), flush=True)


def unfinished(inbox) -> dict:
    """Both implementations here keep unfinished files in folders of this name."""
    sizes = []
    for part in inbox.rglob(".peerdrop-partial/**/*"):
        with suppress(FileNotFoundError):  # it just got its final name
            if part.is_file():
                sizes.append(part.stat().st_size)
    return {"files": len(sizes), "bytes": sum(sizes)}


async def serve(adapter):
    """Answers the kit with the methods of `adapter`, each named as its `op`, until stdin ends."""
    loop, lines = asyncio.get_running_loop(), asyncio.Queue()

    def read():
        for line in sys.stdin.buffer:
            loop.call_soon_threadsafe(lines.put_nowait, line)
        loop.call_soon_threadsafe(lines.put_nowait, None)

    threading.Thread(target=read, daemon=True).start()
    running = set()
    while line := await lines.get():
        request = json.loads(line)
        if request["op"] == "crash":
            break
        task = asyncio.create_task(answer(adapter, request))
        running.add(task)
        task.add_done_callback(running.discard)
    try:
        ending = adapter.crash()
        if inspect.isawaitable(ending):
            await ending
    except Exception as error:
        print(f"crash failed: {type(error).__name__}", file=sys.stderr, flush=True)
        os._exit(1)
    os._exit(0)  # no goodbye to the other peer, and no file tidied


async def answer(adapter, request):
    id, op = request.pop("id"), request.pop("op")
    try:
        work = getattr(adapter, op, None)
        if not work:
            raise Unsupported(f"this adapter has no `{op}`")
        out = {"result": await work(**request) or {}}
    except Unsupported as e:
        out = {"unsupported": str(e)}
    except Exception as e:
        out = {"error": f"{type(e).__name__}: {e}"}
    print(json.dumps({"id": id, **out}), flush=True)
