"""The places for connections from others, and who makes room when they are taken (§9.1)."""

from collections import Counter

HANDSHAKES = 64  # nobody proved a key there yet
CONNECTIONS = 64  # of everybody
OF_ONE_PEER = 8


def crowded(places: dict):
    """The oldest one of the address that has the most. `places`: key -> address, the oldest first."""
    has = Counter(places.values())
    return max(places, key=lambda key: has[places[key]])  # the first of several


class Places:
    """`end`, which each one brings, ends it at once. It is told again with `leaves`."""

    def __init__(self):
        self._ends = {}
        self._handshakes = {}  # key -> address, the oldest first
        self._strangers = {}  # the same, once the handshake is over
        self._peers = {}  # key -> peer id, of every connection

    def arrives(self, key, address: str, end):
        """A handshake begins."""
        self._ends[key], self._handshakes[key] = end, address
        if len(self._handshakes) > HANDSHAKES:
            self._end(crowded(self._handshakes))

    def connects(self, key, peer: str, known: bool) -> bool:
        """`peer` proved its key. False: there is no place for it."""
        address = self._handshakes.pop(key, None)
        if address is None or sum(p == peer for p in self._peers.values()) >= OF_ONE_PEER:
            return False
        self._peers[key] = peer
        if not known:
            self._strangers[key] = address
        if len(self._peers) > CONNECTIONS:
            self._end(crowded(self._strangers) if self._strangers else key)
        return key in self._peers

    def knows(self, key):
        """It is no stranger any more: it has a token or a code, or the person let it in."""
        self._strangers.pop(key, None)

    def leaves(self, key):
        for places in (self._ends, self._handshakes, self._strangers, self._peers):
            places.pop(key, None)

    def _end(self, key):
        end = self._ends[key]
        self.leaves(key)
        end()
