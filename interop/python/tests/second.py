"""A second process on the store of a peer, for the model tests: such as another command, or an app
beside one. `python tests/second.py` does what each line of JSON says, and answers with one."""

import asyncio
import json
import queue
import subprocess
import sys
import threading
from pathlib import Path
from types import SimpleNamespace

from peerdrop_py.peer import Peer, Store
from peerdrop_py.v2 import trust
from peerdrop_py.v2.code import Codes

HERE = Path(__file__).parents[1]


class Second:
    """The side of the test."""

    def __init__(self):
        command = [sys.executable, "-m", "tests.second"]
        self._runs = subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8", cwd=HERE
        )
        self._said: queue.SimpleQueue = queue.SimpleQueue()
        threading.Thread(target=self._listen, daemon=True).start()

    def _listen(self):
        assert self._runs.stdout
        for line in self._runs.stdout:
            self._said.put(json.loads(line))
        self._said.put(EOFError("the second process ended"))

    def says(self, patience=20.0):
        """Its next answer. Raises `queue.Empty` if none came in time."""
        said = self._said.get(timeout=patience)
        if isinstance(said, EOFError):
            raise said
        return said

    def tell(self, home: Path, now: int, what: str, *args):
        assert self._runs.stdin
        self._runs.stdin.write(json.dumps([str(home), now, what, args]) + "\n")
        self._runs.stdin.flush()

    def does(self, home: Path, now: int, what: str, *args):
        self.tell(home, now, what, *args)
        return self.says()

    def die(self):
        """Without a word, in the middle of what it does."""
        self._runs.kill()
        self._runs.wait()
        while not isinstance(self._said.get(timeout=20), EOFError):
            pass
        for pipe in self._runs.stdin, self._runs.stdout:
            assert pipe
            pipe.close()


_running: dict[str, trust.Running] = {}


def _take(grants: trust.Grants, peer, delivery, sizes, local, free, stops):
    """Takes a delivery under a grant. `stops`: it says so before it counts, and waits for its end."""
    items = [{"id": str(n), "kind": "file", "path": str(n), "size": size} for n, size in enumerate(sizes)]
    asked = trust.Asked(delivery, items, sum(sizes), True, True, "nobody", local, lambda _: free, lambda _: 0)
    if stops:
        write = grants._write

        def stop(name, record):
            if name.startswith("uses-"):
                print(json.dumps("counts"), flush=True)
                sys.stdin.read()
            write(name, record)

        grants._write = stop
    said = grants.take(peer, asked)
    if isinstance(said, trust.Running):
        _running[delivery] = said
        return "accept"
    return said


def _end(_, delivery, sent):
    run = _running.pop(delivery)
    run.sent = sent
    run.release()


def _make(grants: trust.Grants, peer, folder, ends, limits):
    grants.make(peer, folder, ends, **limits)


def _unpair(grants: trust.Grants, peer):
    return grants.trust.unpair(peer)


def _pin(grants: trust.Grants, peer, label):
    try:
        grants.trust.pin(peer, [], label)
    except trust.KeyChanged:
        return False
    return True


def _guess(grants: trust.Grants, slot):
    """Whether one more guess at this code is let in."""
    return Codes(grants.folder.parent).admit(slot) is not None


def _revoke_token(grants: trust.Grants, token):
    """As a command that opens no endpoint."""
    Peer.revoke(SimpleNamespace(store=Store(grants.folder.parent), _stop=lambda _: asyncio.Event()), token)  # ty: ignore[invalid-argument-type]


ACTS = {
    "take": _take,
    "end": _end,
    "make": _make,
    "unpair": _unpair,
    "pin": _pin,
    "guess": _guess,
    "revoke_token": _revoke_token,
    "revoke": trust.Grants.revoke,
    "pause": trust.Grants.pause,
}


def main():
    trust._account_home = lambda: None  # ty: ignore[invalid-assignment]
    homes: dict[str, trust.Trust] = {}
    for line in sys.stdin:
        home, now, what, args = json.loads(line)
        trust._now = lambda now=now: now  # ty: ignore[invalid-assignment]
        if home not in homes:
            homes.clear()
            homes[home] = trust.Trust(Path(home))
        print(json.dumps(ACTS[what](homes[home].grants, *args)), flush=True)


if __name__ == "__main__":
    main()
