"""What two hellos make: the one place that says what a session may do."""

from ..rules import Declined, Malformed
from . import frames, hello, identity, route

NO_ROUTE = "no route that both devices allow"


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

    def most_in_one_frame(self) -> int:
        """The most items of a whole offer or delivery status in one frame (§4.5)."""
        most = self.limits["max_items_per_page"]
        return min(most, self.limits["max_total_items"]) if self.has("paged_manifest") else most

    def require(self, capability: str):
        """Stops an operation that needs it. Ask before its offer or fetch (§4.4)."""
        if not self.has(capability):
            raise Unsupported(f"the other peer does not support {capability}")


async def greet(conn, control, ours) -> Negotiated:
    """The initiator says the hello `ours`. Returns what it makes with the other one."""
    await control.say(ours)
    theirs = await control.hear(frames.FIRST_MESSAGE)
    if theirs["type"] == "decline" and "transfer_id" not in theirs:
        raise Declined(theirs["reason"])
    if theirs["type"] != "hello":
        raise Malformed("no hello")
    negotiated = Negotiated(conn.remote_id().to_bytes().hex(), ours, theirs)
    if not await route.reached(conn, route.CONTROL_PATH, negotiated.routes.control_on):
        raise Unsupported(NO_ROUTE)
    return negotiated
