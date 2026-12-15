"""Real files between a client of somebody else and both of our peers, both ways, over version 2.

    uv run python exchange.py --peer PATH_TO_PEERDROP --cwd FOLDER --send COMMAND --receive COMMAND

Both commands run in FOLDER. The client's `--send` command has {link}, {path} and {home} in it, and ends with 0 if all was saved.
Its `--receive` command has {folder} and {home}: it prints its own link, and takes every offer, if
need be by the `y` lines on its stdin. Ends with 0 if every file arrived whole all four times.
"""

import argparse
import asyncio
import os
import re
import shlex
import subprocess
import sys
import tempfile
from pathlib import Path

import live
from live import digests, exe, exe_serves, until
from live_v2 import Person, ends, without_a_token
from peerdrop_py.peer import Peer
from peerdrop_py.v2 import link as links
from peerdrop_py.v2.send import push

CWD = None  # set in main
LINK = re.compile(rb"peerdrop://v2/[^\s\"']+")


def theirs(home, template, **values):
    (live.WORK / home).mkdir(exist_ok=True)
    values["home"] = live.WORK / home
    command = [word.format(**values) for word in shlex.split(template)]
    # `live.ENV` would give it our packages.
    return live.Run(live.WORK / f"{home}-log", *command, stdin=subprocess.PIPE, env=None, cwd=CWD)


def said(run):
    return "".join((run.log / name).read_text("utf-8", "replace")[-2000:] for name in ("out", "err"))


def listens(home, template, folder):
    folder.mkdir()
    run = theirs(home, template, folder=folder)
    run.process.stdin.write(b"y\n" * 100)
    run.process.stdin.flush()
    found = until(lambda: LINK.search((run.log / "out").read_bytes()), "its link")
    return run, found[0].decode()


def arrived(what, into, good, detail):
    same = digests(into) == digests(live.ALBUM.parent)
    live.check(what, good and same, "" if good and same else detail)


async def everything(args):
    ours, rust = live.WORK / "to-python", live.WORK / "to-rust"
    me = await Peer.open(live.WORK / "python", True)

    async def yes(offer):
        return True

    me.inbox, me.ask = ours, yes
    serving = asyncio.create_task(me.serve())
    run = theirs("their-s1", args.send, link=links.write(without_a_token(me)), path=live.ALBUM)
    await asyncio.to_thread(run.wait)
    arrived("their client -> Python", ours, run.code == 0, said(run))
    serving.cancel()
    await asyncio.gather(serving, *me.serving, return_exceptions=True)
    await me.endpoint.close()

    serve = await asyncio.to_thread(exe_serves, "rust", "--inbox", rust)
    run = theirs("their-s2", args.send, link=serve.lines()[0]["link"], path=live.ALBUM)
    ended = asyncio.create_task(asyncio.to_thread(run.wait))
    await Person("rust", serve).says("approve", ended)
    await ended
    arrived("their client -> Rust", rust, run.code == 0, said(run))
    serve.stop()

    into = live.WORK / "from-python"
    run, link = await asyncio.to_thread(listens, "their-r1", args.receive, into)
    me = await Peer.open(live.WORK / "python-s")
    out = await push(me, links.parse(link), paths=[live.ALBUM])
    arrived("Python -> their client", into, set(ends(out).values()) == {"saved"}, out)
    await me.endpoint.close()
    run.stop()

    into = live.WORK / "from-rust"
    run, link = await asyncio.to_thread(listens, "their-r2", args.receive, into)
    (live.WORK / "their.link").write_text(link)
    sent = exe("rust-s", "send", live.ALBUM, "--to", live.WORK / "their.link", "--local", "--protocol", "2")
    await asyncio.to_thread(sent.wait)
    arrived("Rust -> their client", into, sent.code == 0, sent.text()[-2000:])
    run.stop()


def main():
    global CWD
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--peer", required=True, type=Path, help="the built `peerdrop` program")
    parser.add_argument("--cwd", type=Path, help="the folder in which the client's commands run")
    parser.add_argument("--send", required=True)
    parser.add_argument("--receive", required=True)
    args = parser.parse_args()
    live.EXE, CWD = args.peer.resolve(), args.cwd
    with tempfile.TemporaryDirectory(prefix="peerdrop-exchange-", ignore_cleanup_errors=True) as work:
        live.WORK = Path(work).resolve()
        live.ALBUM = live.WORK / "album-of" / "album"
        (live.ALBUM / "a" / "empty folder").mkdir(parents=True)
        (live.ALBUM / "empty.txt").touch()
        (live.ALBUM / "é ü 日本.txt").write_text("a name that is not ASCII", "utf-8")
        (live.ALBUM / "a" / "ten.bin").write_bytes(os.urandom(10_000_000))
        try:
            asyncio.run(everything(args))
        finally:
            for run in live.running:
                run.stop()
    return 0 if live.results and all(live.results) else 1


if __name__ == "__main__":
    sys.exit(main())
