"""A real tree of more than 25,000 items over /peerdrop/2, both ways between this implementation
and another program.

    uv run python live_tree.py --peer PATH_TO_PEERDROP

It takes minutes, most of them for the disk, so `scripts/check.py` does not run it. Each side
refuses a frame over its limit, so a transfer that ends well had none.
"""

import asyncio
import sys
import time

import live
from live import check, digests, exe, exe_serves
from live_v2 import Person, ends, without_a_token
from peerdrop_py.peer import Peer
from peerdrop_py.v2 import frames
from peerdrop_py.v2 import link as links
from peerdrop_py.v2.send import push

# Deeper folders would not fit a path on Windows, below a temporary folder (§6.3).
EMPTY, FILES, DEEP = 24_000, 1_200, 12


def plant(root):
    """Empty folders, files with the same name in many folders, and one folder in another."""
    for n in range(EMPTY):
        (root / f"empty {n % 100}" / f"ordner-ä {n}").mkdir(parents=True)
    for n in range(FILES):
        folder = root / "files" / str(n // 20)
        folder.mkdir(parents=True, exist_ok=True)
        (folder / f"{n}.txt").write_text(str(n) if n % 3 else "")
    at = root
    for n in range(DEEP):
        at /= "d"
        at.mkdir()
        (at / "leaf.txt").write_text(str(n))


async def both():
    tree = live.WORK / "tree-src" / "tree"
    plant(tree)
    want, count = digests(tree.parent), EMPTY + FILES + DEEP
    longest, encode = 0, frames.encode

    def measured(message, limits):
        nonlocal longest
        frame = encode(message, limits)
        longest = max(longest, len(frame) - 4)
        return frame

    frames.encode = measured  # ty: ignore[invalid-assignment]

    into, home = live.WORK / "tree-exe-in", "tree-exe-r"
    serve = await asyncio.to_thread(exe_serves, home, "--inbox", into)
    me = await Peer.open(live.WORK / "tree-own-s")
    start = time.monotonic()
    link = links.parse(serve.lines()[0]["link"])
    sending = asyncio.create_task(push(me, link, paths=[tree]))
    await Person(home, serve).says("approve", sending)
    out = await sending
    got = ends(out)
    good = len(got) == count and set(got.values()) == {"saved"} and digests(into) == want
    about = f"{len(got):,} items, {time.monotonic() - start:.0f} s, longest frame {longest:,}"
    check("v2: own -> peer, a large tree", good, about)
    if not good:
        left = [i for i in out["items"] if i["status"] != "saved"]
        print("   ", out.get("error"), out.get("declined"), len(left), left[:5], flush=True)
    await me.endpoint.close()
    serve.stop()

    into = live.WORK / "tree-own-in"
    own = await Peer.open(live.WORK / "tree-own-r", True)

    async def ask(offer):
        return len(offer["items"]) == count and "manifest" in offer

    own.inbox, own.ask = into, ask
    serving = asyncio.create_task(own.serve())
    link = live.WORK / "tree.link"
    link.write_text(links.write(without_a_token(own)))
    run = exe("tree-exe-s", "send", tree, "--to", link, "--local", "--protocol", "2")
    await asyncio.to_thread(run.wait)
    good = run.code == 0 and digests(into) == want
    check("v2: peer -> own, a large tree", good, f"{run.seconds:.0f} s")
    if not good:
        print("   ", run.code, run.text()[-600:], flush=True)
    serving.cancel()
    await asyncio.gather(serving, *own.serving, return_exceptions=True)
    await own.endpoint.close()


if __name__ == "__main__":
    live.LIMIT = 1500
    sys.exit(live.main([lambda: asyncio.run(both())]))
