"""The commands: `send` to a link, and `receive` into a folder."""

import argparse
import asyncio
import contextlib
import ipaddress
import os
import socket
import sys
import threading
from pathlib import Path

from iroh import iroh_ffi as iroh

from . import VERSION, link, names, route
from .peer import Peer
from .receive import Receiver
from .send import Sending, pipe_of

HOME = Path.home() / ".peerdrop-lite"
WHY_NOT = {
    "local_only": "this program cannot keep its socket on the local network, so it refuses local_only (§5.1)",
}


def say(text, file=sys.stdout):
    print(text, file=file, flush=True)


def amount(size) -> str:
    if size is None:
        return "unknown size"
    for unit in ("bytes", "KB", "MB", "GB"):
        if size < 1000 or unit == "GB":
            return f"{size:.0f} {unit}" if unit == "bytes" else f"{size:.1f} {unit}"
        size /= 1000


# --- send ---


async def resolved(hosts) -> list:
    """The addresses of `h=` names, by the DNS of the system. A name that is not found is no error."""
    out, loop = [], asyncio.get_running_loop()
    for host in hosts[:4]:
        name, _, port = host.rpartition(":")
        with contextlib.suppress(OSError, TimeoutError):
            async with asyncio.timeout(5):
                found = await loop.getaddrinfo(name, int(port), type=socket.SOCK_DGRAM)
            for *_, where in found:
                ip = ipaddress.ip_address(where[0].split("%")[0])
                out.append(f"[{ip}]:{port}" if ip.version == 6 else f"{ip}:{port}")
    return out


async def send(args) -> int:
    text = Path(args.to[1:]).read_text("utf-8").strip() if args.to.startswith("@") else args.to
    to = link.parse(text)
    relays, addrs, hosts = link.hints(to, args.policy)
    if to.token or to.mode != "push":
        addrs = addrs or ["127.0.0.1:1"]  # `Sending` says why it stops, and does not dial
    else:
        addrs = list(dict.fromkeys([*addrs, *await resolved(hosts)]))
    if not addrs:
        more = " It has only a relay, and this program uses none." if relays else ""
        say(f"The link has no address that this program can reach.{more}", sys.stderr)
        return 1
    pipe = (args.name, pipe_of("-")) if args.stdin else None
    peer = await Peer.open(args.home)
    sending = Sending(
        peer, to._replace(addrs=tuple(addrs)), args.paths, pipe, args.delivery, digests=args.digests, policy=args.policy
    )
    for path, why in sending.left_out:
        say(f"not offered  {path}: {why}", sys.stderr)
    say(f"to {to.peer} (fingerprint {link.fingerprint(to.peer)})", sys.stderr)
    say(f"delivery {sending.delivery}", sys.stderr)
    work = asyncio.create_task(sending.run())
    try:
        out = await asyncio.shield(work)
    except asyncio.CancelledError:  # Ctrl-C
        sending.cancel()
        out = await work
    await peer.close()
    for path, end in out["items"].items():
        say(f"{end:14} {path}")
    if out["why"]:
        say(out["why"], sys.stderr)
    good = bool(out["items"]) and all(end == "saved" for end in out["items"].values()) and not out["left_out"]
    if not good and "unconfirmed" in out["items"].values():
        say("Unconfirmed files may have arrived: ask the other person before you send them again.", sys.stderr)
    if not good and not out["declined"] and not args.stdin:
        say(f"To go on with the same delivery, add: --delivery {out['delivery']}", sys.stderr)
    return 0 if good else 1


# --- receive ---


class Person:
    """Asks on the terminal, one question at a time."""

    def __init__(self, yes):
        self.yes, self.turn = yes, asyncio.Lock()

    async def ask(self, question) -> bool:
        shown = question["labels"]
        about = ", ".join(filter(None, (shown["device_name"], shown["app"], shown["device_kind"])))
        async with self.turn:
            items = question["items"]
            size = sum(i["size"] or 0 for i in items)
            say(f"\n{question['peer']}\n  fingerprint {link.fingerprint(question['peer'])}")
            say(f"  calls itself: {about or '(nothing)'}")
            say(f"  offers {len(items)} items, {amount(size)}:")
            for item in items[:20]:
                what = "folder" if item["kind"] == "dir" else amount(item["size"])
                say(f"    {link.plain(item['path'])} ({what})")
            if len(items) > 20:
                say(f"    and {len(items) - 20} more")
            if question["left_out"]:
                say(f"  {len(question['left_out'])} items cannot be saved here and are left out")
            if self.yes:
                return True
            return (await self._line("  Take them? [y/N] ")).strip().lower() in ("y", "yes")

    @staticmethod
    async def _line(prompt) -> str:
        # A daemon thread, so that a question nobody answers does not keep the program alive.
        loop = asyncio.get_running_loop()
        line = loop.create_future()

        def read():
            try:
                text = input(prompt)
            except (EOFError, OSError):
                text = ""
            with contextlib.suppress(RuntimeError):
                loop.call_soon_threadsafe(lambda: line.done() or line.set_result(text))

        threading.Thread(target=read, daemon=True).start()
        return await line


def told(event):
    match event["event"]:
        case "received":
            for path, end in event["items"].items():
                say(f"{end:14} {link.plain(path)}")
        case "declined":
            say(f"declined: {event['reason']}")
        case "not_marked":
            say(f"The disk has no place for the mark of a download: {link.plain(event['path'])}", sys.stderr)
        case "protocol_error":
            say(f"{event['peer'][:10]}… broke the protocol: {event['why']}", sys.stderr)
        case "error":
            say(f"error: {event['why']}", sys.stderr)


async def receive(args) -> int:
    peer = await Peer.open(args.home, listens=True)
    receiver = Receiver(peer, args.into, Person(args.yes).ask, max_bytes=args.max_bytes, tell=told)
    # Only those on the local network: from anywhere else, strangers are refused (§9.1).
    addresses = [a for a in peer.addresses() if route.is_local(a)]
    say(f"saving into {receiver.inbox.path}")
    say(f"fingerprint {link.fingerprint(peer.id)}")
    say(str(link.Link(peer.id, addrs=tuple(addresses))))
    say("Only devices on this network can send. Ctrl-C ends.", sys.stderr)
    serving = asyncio.create_task(receiver.serve())
    try:
        await asyncio.shield(serving)
    except asyncio.CancelledError:
        receiver.cancel()
        with contextlib.suppress(TimeoutError):
            async with asyncio.timeout(3):
                while receiver.sessions:
                    await asyncio.sleep(0.05)
        serving.cancel()
        await peer.close()
    return 0


# --- The command line ---


def policy(text):
    if text in WHY_NOT:
        raise argparse.ArgumentTypeError(WHY_NOT[text])
    if text not in ("auto", "direct_only", "private_only"):
        raise argparse.ArgumentTypeError("auto, direct_only or private_only")
    return text


def parsed(argv):
    parser = argparse.ArgumentParser(prog="peerdrop-lite", description="Sends and receives files over PeerDrop v2.")
    parser.add_argument("--version", action="version", version=VERSION)
    parser.add_argument("--home", type=Path, default=HOME, help=f"where the key and the records are (default {HOME})")
    commands = parser.add_subparsers(dest="command", required=True)
    out = commands.add_parser("send", help="send files and folders to a link")
    out.add_argument("to", metavar="LINK", help="a peerdrop://v2/ link, or @FILE with one in it")
    out.add_argument("paths", nargs="*", metavar="PATH")
    out.add_argument("--stdin", action="store_true", help="also send the standard input, as --name")
    out.add_argument("--name", default="stdin", help="the name of the standard input")
    out.add_argument("--delivery", metavar="ID", help="go on with an earlier delivery")
    out.add_argument("--digests", action="store_true", help="read each file first, and offer its BLAKE3 digest")
    out.add_argument("--policy", type=policy, default="auto", help="auto, direct_only or private_only (§5)")
    into = commands.add_parser("receive", help="listen, print a link, and save what arrives")
    into.add_argument("into", metavar="FOLDER")
    into.add_argument("--yes", action="store_true", help="take every offer from this network without asking")
    into.add_argument("--max-bytes", type=int, metavar="N", help="the most that one transfer may have")
    args = parser.parse_args(argv)
    if args.command == "send":
        if not args.paths and not args.stdin:
            parser.error("name at least one PATH")
        if not names.is_safe(args.name) or "/" in args.name:
            parser.error("--name cannot be sent")
        from .wire import is_id

        if args.delivery is not None and not is_id(args.delivery):
            parser.error("--delivery is 1 to 64 letters, digits, _ or -")
    elif args.max_bytes is not None and not 1 <= args.max_bytes < 2**53:
        parser.error("--max-bytes is at least 1")
    return args


def main() -> int:
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8", errors="replace")
    args = parsed(sys.argv[1:])
    try:
        return asyncio.run((send if args.command == "send" else receive)(args))
    except KeyboardInterrupt:
        return 130
    except link.BadLink as e:
        say(f"The link is not good: {e}", sys.stderr)
    except iroh.IrohError as e:
        say(f"error: {e.message()}", sys.stderr)
    except (OSError, RuntimeError, ValueError) as e:
        say(f"error: {e}", sys.stderr)
    finally:
        with contextlib.suppress(OSError):
            sys.stdout.flush()
    return 1


def run():
    code = main()
    sys.stdout.flush()
    sys.stderr.flush()
    os._exit(code)  # a question that waits for a line would hold the program up


if __name__ == "__main__":
    run()
