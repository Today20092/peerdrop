"""The peers that a person paired with (§11.3), and those they unpaired. A record says who a peer is.
It gives access to nothing: folders have their tokens, and an offer still asks the person."""

import asyncio
import time

from .code import Records, whole
from .holding import Holding
from .identity import _shown, fingerprint
from .link import Link
from .room import Room


class KeyChanged(ValueError):
    """Another key than the one that was paired has this name. Nothing was paired: a person has to
    check which one is right. `other` is the record of the paired one."""

    def __init__(self, other: dict):
        super().__init__(f"{other['label']} is paired with another key")
        self.other = other


class Trust(Records):
    """The records of one home, each with `peer`, `label`, `trust` (`paired` or `revoked`),
    `paired`, `revoked` (both times) and `addrs`.

    shortcut: `addrs` stay those of the pairing, and this peer has no lookup; pair again when a
    device moved.
    """

    kind = "peers"

    def __init__(self, home):
        super().__init__(home)
        self.room = Room(home)  # the only one of this home: it knows what is being written now
        self.room.trust = self

    def peers(self) -> list[dict]:
        """Every peer that was paired once, also those unpaired since."""
        # A record removed since the glob is left out.
        return [r for file in self.folder.glob("*.json") if (r := self._read(file.stem))]

    def peer(self, id: str) -> dict | None:
        return self._read(id)

    def paired(self, id: str) -> dict | None:
        record = self._read(id)
        return record if record and record["trust"] == "paired" else None

    def revoked(self, id: str) -> bool:
        return bool(self._read(id)) and not self.paired(id)

    def link(self, id: str) -> Link:
        """Where a paired peer was last. Dialling it reaches this key or nobody."""
        if not (record := self.paired(id)):
            raise ValueError("that peer is not paired")
        return Link(id, "push", [], record["addrs"], None)

    def key_changed(self, name: str, id: str) -> dict | None:
        """The paired peer that has this name while `id` is another key: somebody pretends, or the
        device was set up anew. Warn the person. It never becomes trusted on its own."""
        same = (r for r in self.peers() if r["label"].lower() == name.lower() and r["peer"] != id)
        return next((r for r in same if r["trust"] == "paired"), None)

    @whole
    def unpair(self, id: str) -> bool:
        """Ends the trust at once, on this side only. The record stays, so that this peer is kept
        out also where a stranger may ask. False if it was not paired. Permissions that depend on
        that trust end first (§11.11), so that a crash leaves none of a peer that is out, and the room
        that this peer reserved for it is free. If that fails, the trust ends all the same, and then the error comes."""
        try:
            try:
                Holding(self.folder.parent).end_trust(id)
            finally:
                self.room.free(id)
        finally:
            if record := self.paired(id):
                self._write(id, record | {"trust": "revoked", "revoked": time.time()})
        if record:
            self.room.trim_ended()
        return bool(record)

    @whole
    def pin(self, id: str, addrs, claims: str, label=None, replace=None) -> dict:
        """Trusts a peer. `replace`: the id of the paired peer that the person was shown as the one
        with this name, and agreed to replace. It is unpaired, and no other ever is."""
        known = self.paired(id) or {"label": ""}
        label = _shown(label or "") or known["label"] or _shown(claims) or fingerprint(id)
        if other := self.key_changed(label, id):
            if replace != other["peer"]:
                raise KeyChanged(other)
            # First, so that a crash leaves nobody trusted rather than both.
            self.unpair(other["peer"])
        record = {"peer": id, "label": label, "trust": "paired", "paired": time.time(),
                  "revoked": None, "addrs": list(addrs)}  # fmt: skip
        self._write(id, record)
        return record

    def stands(self, record: dict | None) -> bool:
        """Whether the peer of `record` is still paired by that same yes. Nothing ends a None."""
        return not record or (self.paired(record["peer"]) or {}).get("paired") == record["paired"]

    async def unpaired(self, record: dict | None):
        """Returns once `record` stands no more. It looks once a second, so ask `stands` as well
        where an answer comes in."""
        while self.stands(record):
            await asyncio.sleep(1)
