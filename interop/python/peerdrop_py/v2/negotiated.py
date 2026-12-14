"""What two hellos make: the one place that says what a session may do."""

from . import hello, identity, route


class Unsupported(Exception):
    """The peers lack what this operation needs, so it was not sent (§4.4)."""


class Negotiated:
    """The result of both hellos. It keeps them whole, so that what a capability puts there, such
    as a `challenge`, is at hand.

    `peer_id` is who the transport proved the other side to be. `labels` are what it says about
    itself. `limits` bind both peers (§4.5), and `routes` is what both policies allow (§5.2).
    """

    def __init__(self, peer_id: str, ours: dict, theirs: dict):
        self.peer_id, self.ours, self.theirs = peer_id, ours, theirs
        self.fingerprint = identity.fingerprint(peer_id)
        self.labels = identity.labels(theirs)
        self.limits = hello.effective(ours["limits"], theirs["limits"])
        policies = (route.POLICIES[h["route_policy"]] for h in (ours, theirs))
        self.routes = next(policies).both(next(policies))

    def has(self, capability: str) -> bool:
        """Whether both peers have it (§4.3)."""
        return all(capability in h["capabilities"] for h in (self.ours, self.theirs))

    def require(self, capability: str):
        """Stops an operation that needs it. Ask before its offer or fetch (§4.4)."""
        if not self.has(capability):
            raise Unsupported(f"the other peer does not support {capability}")
