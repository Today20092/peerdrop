"""Try a way to connect that needs no iroh (docs/protocol/extensions/lan-bindings.md). An experiment.

    uv run python lan.py receive --address 192.168.1.20 --link-file link --into inbox
    uv run python lan.py send --link-file link FILE...

`receive` writes the link file, which lets whoever reads it send. Both devices must be on one local
network. It prints one JSON object for each event and keeps its key in `--home`.
"""

import argparse
import asyncio
import json
import os
import sys
from dataclasses import replace
from pathlib import Path

from peerdrop_py.bindings import hints, lan_quic, lan_tcp, with_hints
from peerdrop_py.peer import Declined, Lost, Peer, Store
from peerdrop_py.v2 import link as links
from peerdrop_py.v2.send import push

BINDINGS = {b.binding: b for b in (lan_tcp.Endpoint, lan_quic.Endpoint)}


def say(event):
    print(json.dumps(event), flush=True)


def arguments():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--home", type=Path, default=Path("~/.peerdrop-py-lan").expanduser())
    p.add_argument("--binding", choices=BINDINGS, default="lan-tcp", help="the same on both devices")
    commands = p.add_subparsers(dest="command", required=True)
    receive = commands.add_parser("receive")
    receive.add_argument("--address", required=True, help="this device's address on the local network")
    receive.add_argument("--port", type=int, default=0)
    receive.add_argument("--into", type=Path, required=True)
    send = commands.add_parser("send")
    send.add_argument("paths", nargs="+", type=Path)
    for command in (receive, send):
        command.add_argument("--link-file", type=Path, required=True)
    return p.parse_args()


async def run(args) -> int:
    store = Store(args.home)
    receives = args.command == "receive"
    hint = f"x-{args.binding}"
    endpoint = await BINDINGS[args.binding].bind(
        store.secret_key(), args.address if receives else "127.0.0.1", args.port if receives else 0
    )
    peer = Peer(endpoint, store, say)
    try:
        if receives:
            args.into.mkdir(parents=True, exist_ok=True)
            text = links.write(replace(peer.issue("push", args.into), addrs=[]))
            flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC
            with os.fdopen(os.open(args.link_file, flags, 0o600), "w") as f:
                f.write(with_hints(text, hint, endpoint.bound_sockets()) + "\n")
            say({"event": "listening", "id": peer.id})
            await peer.serve()
        text = args.link_file.read_text("utf-8").strip()
        out = await push(peer, replace(links.parse(text), relays=[], hosts=[], addrs=hints(text, hint)), args.paths)
        ok = all(item["status"] in ("saved", "received") for item in out["items"])
        say({"event": "done", "ok": ok, **out})
        return 0 if ok else 1
    finally:
        await endpoint.close()


if __name__ == "__main__":
    try:
        sys.exit(asyncio.run(run(arguments())))
    except KeyboardInterrupt:
        sys.exit(130)
    except (Declined, Lost, OSError, ValueError) as e:
        say({"event": "done", "ok": False, "reason": getattr(e, "reason", None) or str(e) or type(e).__name__})
        sys.exit(1)
