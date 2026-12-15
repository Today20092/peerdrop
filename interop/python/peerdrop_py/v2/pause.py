"""What stops a transfer or some of its items (§6.7), and what each side tells of its work (§6.6)."""

import asyncio
import time
from typing import NamedTuple

from ..rules import MAX_INT, Malformed

EVERY = 0.25  # seconds between two messages of `progress`
CROSSING = 1  # seconds for a word that was already on its way
# The most bytes of a `pause` or `cancel` around its ids, and of one id.
AROUND, EACH = 256, 67


class Stop(NamedTuple):
    halt: str  # "pause" or "cancel"
    ids: frozenset | None = None  # None: the whole transfer
    reason: str = "user_cancelled"

    def within(self, offered) -> "Stop | None":
        """Without the ids that are not `offered`. None if none is left."""
        if self.ids is None:
            return self
        ids = self.ids & offered
        return self._replace(ids=ids) if ids else None

    def messages(self, transfer, limits) -> list[dict]:
        """The messages that say it, each within `limits`."""
        message = {"type": self.halt, "transfer_id": transfer, "reason": self.reason}
        if self.ids is None:
            return [message]
        ids, most = sorted(self.ids), (limits.control - AROUND) // EACH
        return [message | {"item_ids": ids[n : n + most]} for n in range(0, len(ids), most)]


def heard(message, transfer, offered) -> Stop:
    """What the other peer sent, if it names only what was `offered`."""
    if message["type"] not in ("pause", "cancel") or message["transfer_id"] != transfer:
        raise Malformed("not expected during a transfer")
    ids = message.get("item_ids")
    if ids is not None and not offered.issuperset(ids):
        raise Malformed("an item that was not offered")
    ids = None if ids is None else frozenset(ids)
    return Stop(message["type"], ids, message["reason"])


class Stops:
    """Every stop so far that changed something, in order. A cancel wins. The other peer may say the
    same for ever, so a repetition is not kept."""

    def __init__(self):
        self.all, self._more = [], asyncio.Event()
        self._whole, self._named = None, {}

    def add(self, stop: Stop):
        done = (stop.halt, "cancel")
        if self._whole in done:
            return
        if stop.ids is None:
            self._whole = stop.halt
        else:
            stop = stop._replace(ids=frozenset(i for i in stop.ids if self._named.get(i) not in done))
            if not stop.ids:
                return
            self._named |= dict.fromkeys(stop.ids, stop.halt)
        self.all.append(stop)
        self._more.set()
        self._more = asyncio.Event()

    def halt(self) -> str | None:
        """How the whole transfer was stopped."""
        return self._whole

    def halt_of(self, id) -> str | None:
        """How this item was stopped, alone or with the whole transfer."""
        halts = self._whole, self._named.get(id)
        return "cancel" if "cancel" in halts else halts[0] or halts[1]

    def halt_by_name(self, id) -> str | None:
        return self._named.get(id)

    async def until(self, ready):
        while not ready():
            await self._more.wait()

    async def after(self, seen: int):
        """Returns once there are more than `seen`."""
        await self.until(lambda: len(self.all) > seen)


class Board:
    """What this side has to tell of its items: those that changed since it last told."""

    def __init__(self, transfer):
        self.transfer, self._changed, self._told, self.changes = transfer, {}, 0, 0

    def hashed(self, id, done, verified):
        self._put(id, {"phase": "verifying_existing", "bytes_done": done, "bytes_verified": verified})

    def moved(self, id, done):
        self._put(id, {"phase": "transferring", "bytes_done": done})

    def _put(self, id, what):
        self._changed[id] = {"id": id, **what}
        self.changes += 1

    def ended(self, id):
        """Nothing more is told of this item."""
        self._changed.pop(id, None)

    def next(self) -> dict | None:
        """What is new, unless it told something just now."""
        if not self._changed or time.monotonic() - self._told < EVERY:
            return None
        self._told = time.monotonic()
        items = [self._changed.pop(id) for id in list(self._changed)[:64]]
        return {"type": "progress", "transfer_id": self.transfer, "items": items}


class Told:
    """What the other peer told of its work. Only a number that grows counts, and only up to the
    item's size, so talk alone moves no deadline."""

    def __init__(self, sizes: dict):
        self._said = {id: [MAX_INT if size is None else size, 0] for id, size in sizes.items()}
        self.total = 0

    def hear(self, progress):
        for item in progress.get("items", ()):
            if said := self._said.get(item["id"]):
                hashes = item["phase"] == "verifying_existing"
                now = item.get("bytes_verified", 0) if hashes else item["bytes_done"]
                more = max(0, min(now, said[0]) - said[1])
                said[1] += more
                self.total += more

    def forget(self, id):
        self._said.pop(id, None)
