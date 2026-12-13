"""PeerDrop in Python. Every event is one JSON object on stdout."""

import argparse
import asyncio
import json
import os
import signal
import sys
from pathlib import Path

from . import rules
from .peer import FINAL, AskPerson, Declined, Lost, Peer


def say(event):
    print(json.dumps(event), flush=True)


def parser():
    p = argparse.ArgumentParser(prog="python -m peerdrop_py", description=__doc__)
    p.add_argument(
        "--home",
        default=os.environ.get("PEERDROP_PY_HOME", "~/.peerdrop-py"),
        help="where the key, tokens and delivery records are kept",
    )
    commands = p.add_subparsers(dest="command", required=True)
    send = commands.add_parser("send", help="push files and folders to a link")
    send.add_argument("--to-link-file", required=True)
    send.add_argument("--id", help="your own delivery id")
    send.add_argument("--accept-copy", action="store_true", help="go on, even for a second copy")
    send.add_argument("paths", nargs="+")
    check = commands.add_parser("check", help="ask whether a delivery arrived")
    check.add_argument("--to-link-file", required=True)
    check.add_argument("id", help="the delivery_id that `send` printed")
    receive = commands.add_parser("receive", help="listen, and save what the link's holder sends")
    receive.add_argument("--into", required=True, type=Path)
    receive.add_argument("--link-file", required=True, help="written; whoever reads it can send")
    share = commands.add_parser("share", help="let the link's holder fetch one file or folder")
    share.add_argument("path", type=Path)
    share.add_argument("--link-file", required=True, help="written; whoever reads it can fetch")
    fetch = commands.add_parser("fetch", help="fetch what a link shares")
    fetch.add_argument("--link-file", required=True)
    fetch.add_argument("--into", required=True, type=Path)
    fetch.add_argument("--accept-new", action="store_true", help="also if the share has changed")
    return p


async def listen(peer, args):
    if args.command == "receive":
        args.into.mkdir(parents=True, exist_ok=True)
        link = peer.issue("push", args.into)
    else:
        link = peer.issue("pull", args.path.resolve(strict=True))
    flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC
    with os.fdopen(os.open(args.link_file, flags, 0o600), "w") as f:
        f.write(rules.format_link(link) + "\n")
    say({"event": "listening", "id": peer.id})
    serving = asyncio.create_task(peer.serve())
    await peer.cancelled.wait()
    serving.cancel()
    if peer.serving:  # a moment for the last messages
        await asyncio.wait(peer.serving, timeout=2)
    await asyncio.gather(serving, return_exceptions=True)


async def run(args) -> int:
    listens = args.command in ("receive", "share")
    if not listens:
        file = args.link_file if args.command == "fetch" else args.to_link_file
        link = rules.parse_link(Path(file).read_text("utf-8"))
        if link.mode != ("pull" if args.command == "fetch" else "push"):
            raise ValueError("this link is for the other direction")
        if getattr(args, "id", None):
            rules.valid_id(args.id)
    peer = await Peer.open(Path(args.home).expanduser(), listens, say)
    loop = asyncio.get_running_loop()
    signal.signal(signal.SIGINT, lambda *_: loop.call_soon_threadsafe(peer.cancel))
    try:
        if listens:
            await listen(peer, args)
            return 0
        if args.command == "check":
            say(await peer.check(link, args.id))
            return 0
        if args.command == "send":
            out = await peer.push(link, args.paths, None, args.id, args.accept_copy)
        else:
            out = await peer.fetch(link, args.into, accept_new=args.accept_new)
        ok = all(r["status"] in FINAL for r in out["items"])
        say({"event": "done", "ok": ok, **out})
        return 0 if ok else 1
    finally:
        await peer.endpoint.close()


def main() -> int:
    try:
        return asyncio.run(run(parser().parse_args()))
    except (Lost, EOFError):
        reason = "connection_lost"
    except Declined as e:
        reason = e.reason
    except rules.Malformed as e:
        reason = f"broken protocol: {e}"
    except (AskPerson, ValueError, OSError) as e:
        reason = str(e)
    say({"event": "done", "ok": False, "reason": reason})
    return 1


if __name__ == "__main__":
    sys.exit(main())
