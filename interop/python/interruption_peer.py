"""A small v2 peer process for interruption_matrix.py. One side of one generated transfer."""

import argparse
import asyncio
import json
import time
from dataclasses import replace
from pathlib import Path

from peerdrop_kit.script import loopback
from peerdrop_py import rules
from peerdrop_py.peer import Peer
from peerdrop_py.v2 import frames, receive, send
from peerdrop_py.v2 import link as links


def say(event):
    print(json.dumps(event), flush=True)


def direct_link(peer):
    addrs = loopback(peer.endpoint.addr().direct_addresses())
    return links.write(rules.Link(peer.id, "push", [], addrs, None))


def local_link(path):
    link = links.parse(Path(path).read_text("utf-8"))
    return replace(link, addrs=loopback(link.addrs), relays=[], hosts=[])


async def consent(offer):
    return True


def partial_bytes(inbox):
    folder = inbox / rules.PARTIALS
    if not folder.is_dir():
        return 0
    total = 0
    for file in folder.iterdir():
        try:
            total += file.stat().st_size
        except OSError:
            pass
    return total


async def receive_peer(args):
    if args.silence:
        frames.DATA = args.silence
        frames.NO_CHANGE = args.silence
    active = set()
    watcher = None
    if args.fault == "sender-leaves":
        serve = receive.serve

        async def tell(conn):
            # `close_reason` would name this side's own close once it follows.
            say({"event": "left", "reason": await conn.closed()})

        async def serve_and_tell(peer, conn):
            telling = asyncio.create_task(tell(conn))
            try:
                return await serve(peer, conn)
            finally:
                await telling

        setattr(receive, "serve", serve_and_tell)  # noqa: B010
    elif args.fault == "cut":
        original_serve = receive.serve

        async def serve_with_connection(peer, conn):
            active.add(conn)
            try:
                return await original_serve(peer, conn)
            finally:
                active.discard(conn)

        setattr(receive, "serve", serve_with_connection)  # noqa: B010

        async def cut_later():
            while partial_bytes(Path(args.inbox)) < args.after:
                await asyncio.sleep(0.005)
            for conn in list(active):
                conn.close(frames.DONE, b"")

        watcher = asyncio.create_task(cut_later())
    elif args.fault == "lost-receipt":
        original_say = receive.Serving._say_all
        dropped = False

        async def say_all(self, message, entries, offer):
            nonlocal dropped
            if message.get("type") == "complete" and not dropped:
                dropped = True
                self.conn.close(frames.DONE, b"")
                return
            await original_say(self, message, entries, offer)

        setattr(receive.Serving, "_say_all", say_all)

    inbox = Path(args.inbox)
    inbox.mkdir(parents=True, exist_ok=True)
    peer = await Peer.open(Path(args.home), True)
    peer.inbox, peer.ask = inbox, consent
    link_file = Path(args.link_file)
    link_file.write_text(direct_link(peer), "utf-8")
    say({"event": "ready", "id": peer.id})
    serving = asyncio.create_task(peer.serve())
    try:
        await peer.cancelled.wait()
    finally:
        if watcher:
            watcher.cancel()
        serving.cancel()
        await asyncio.gather(serving, return_exceptions=True)
        await peer.endpoint.close()


async def send_peer(args):
    if args.claim:
        say({"event": "done", "items": [{"id": "1", "status": "saved"}]})
    peer = await Peer.open(Path(args.home), False)
    link = local_link(args.link_file)
    original_body = send.Sending._send_body

    if args.rate or args.fault == "cut":

        async def body(self, stream, source, hasher, size, first, pack, run):
            started = time.monotonic()
            sent = 0
            connection = self.conn

            class Out:
                async def write_all(self, data):
                    nonlocal sent
                    await stream.write_all(data)
                    sent += len(data)
                    if args.fault == "cut" and sent >= args.after:
                        connection.close(frames.DONE, b"")
                        raise rules.Lost

            async def read(reader, requested):
                if args.rate:
                    due = sent / args.rate - (time.monotonic() - started)
                    if due > 0:
                        await asyncio.sleep(due)
                return await run(reader, min(requested, 64 * 1024))

            return await original_body(self, Out(), source, hasher, size, first, pack, read)

        setattr(send.Sending, "_send_body", body)

    if args.fault == "lost-receipt":
        original_completed = send.Sending._completed
        dropped = False

        def completed(self, message):
            nonlocal dropped
            if message.get("type") == "complete" and not dropped:
                dropped = True
                self.conn.close(frames.DONE, b"")
                raise rules.Lost
            return original_completed(self, message)

        setattr(send.Sending, "_completed", completed)

    name = Path(args.source).name
    try:
        async with asyncio.timeout(args.timeout):
            out = await send.push(peer, link, paths=[Path(args.source)], delivery=args.id)
    except TimeoutError:
        out = {
            "event": "done",
            "delivery_id": args.id,
            "items": [{"id": "1", "path": name, "status": "not_delivered"}],
            "error": "timeout",
        }
    except Exception as error:
        out = {
            "event": "done",
            "delivery_id": args.id,
            "items": [{"id": "1", "path": name, "status": "not_delivered"}],
            "error": type(error).__name__,
        }
    finally:
        await peer.endpoint.close()
    if not args.claim:
        say({"event": "done", **out})


async def check_peer(args):
    peer = await Peer.open(Path(args.home), False)
    link = local_link(args.link_file)
    try:
        async with asyncio.timeout(10):
            result = await send.check(peer, link, args.id)
    except Exception as error:
        result = {"state": "error", "items": {}, "error": type(error).__name__}
    finally:
        await peer.endpoint.close()
    say({"event": "check", **result})


def parser():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--home", required=True)
    role = p.add_subparsers(dest="role", required=True)
    recv = role.add_parser("receive")
    recv.add_argument("--inbox", required=True)
    recv.add_argument("--link-file", required=True)
    recv.add_argument("--fault", choices=("none", "cut", "sender-leaves", "lost-receipt"), default="none")
    recv.add_argument("--after", type=int, default=128 * 1024)
    recv.add_argument("--silence", type=float, default=0)
    snd = role.add_parser("send")
    snd.add_argument("--link-file", required=True)
    snd.add_argument("--source", required=True)
    snd.add_argument("--id", required=True)
    snd.add_argument("--fault", choices=("none", "cut", "lost-receipt"), default="none")
    snd.add_argument("--rate", type=int, default=0)
    snd.add_argument("--after", type=int, default=128 * 1024)
    snd.add_argument("--timeout", type=float, default=8)
    snd.add_argument("--claim", action="store_true", help="broken on purpose: say saved before sending")
    check = role.add_parser("check")
    check.add_argument("--link-file", required=True)
    check.add_argument("--id", required=True)
    return p


def main():
    args = parser().parse_args()
    if args.role == "receive":
        asyncio.run(receive_peer(args))
    elif args.role == "send":
        asyncio.run(send_peer(args))
    else:
        asyncio.run(check_peer(args))


if __name__ == "__main__":
    main()
