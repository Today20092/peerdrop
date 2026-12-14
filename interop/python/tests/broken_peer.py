"""An adapter for a peer that is broken on purpose: python broken_peer.py HOW"""

import asyncio
import os
import shutil
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "adapters"))

from python_peer import Adapter, event, serve
from peerdrop_py import peer
from peerdrop_py.v2 import send


def wrong_trailer():
    """Its streams end in a digest of zeros."""
    right = send.Sending._send_body

    async def body(*args):
        await right(*args)
        return bytes(32)

    send.Sending._send_body = body


def downgrade():
    """It offers without the proof that the other peer cannot check."""
    right = Adapter.send

    async def send(self, **request):
        await right(self, **{**request, "token": None})

    Adapter.send = send


def false_saved():
    """It says `saved`, and throws the file away."""
    peer.Peer._move = lambda self, partial, root, name, intend: partial.unlink()


def writes_over():
    """It puts the second of two names for one place over the first."""
    peer.Peer._move = lambda self, partial, root, name, intend: os.replace(partial, root / "one")


def forgetful():
    """Not broken, but minimal: it knows nothing of earlier deliveries once it is opened again."""
    opened = Adapter.open

    async def open(self, side, home, **more):
        shutil.rmtree(Path(home) / "deliveries", ignore_errors=True)
        return await opened(self, side, home, **more)

    Adapter.open = open


def moves():
    """Not broken: it comes back on another port."""
    opened = Adapter.open

    async def open(self, side, home, **more):
        (Path(home) / "port").unlink(missing_ok=True)
        return await opened(self, side, home, **more)

    Adapter.open = open


def claims_a_download():
    """It hands its files to a browser, and still says `saved` (§6.8)."""

    async def describe(self):
        return {"name": "broken", "version": "1", "storage": "handed_off"}

    Adapter.describe = describe


def refuses_a_token():
    """Not broken, but minimal: without `token` it refuses such a link before it dials (§4.4)."""
    right = Adapter.send

    async def send(self, token, paths, **more):
        if token:
            return event("ended", items={Path(p).name: "not_delivered" for p in paths})
        await right(self, token=token, paths=paths, **more)

    Adapter.send = send


def no_adapter():
    sys.exit("it broke")


if __name__ == "__main__":
    {f.__name__: f for f in (wrong_trailer, downgrade, false_saved, writes_over, forgetful, moves, claims_a_download, refuses_a_token, no_adapter)}[sys.argv[1]]()
    asyncio.run(serve(Adapter()))
