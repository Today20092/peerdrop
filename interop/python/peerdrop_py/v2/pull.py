"""The side that asks for files (§6.9)."""

import asyncio
import secrets
from contextlib import suppress
from pathlib import Path

from iroh import iroh_ffi as iroh

from .. import peer as shared
from ..rules import Declined, Lost, Malformed
from . import capability, frames, hello, route, token
from . import link as links
from .negotiated import NO_ROUTE, Unsupported, greet
from .pause import Stops
from .persistent import Session, one_of
from .receive import Serving
from .session import Control, Streams, race, refuse_others

OTHER = "another_delivery"


async def fetch(
    peer, link, into, delivery=None, accept_new=False, choose=None, about=shared.ABOUT, previews=None
) -> dict:
    """Takes into the folder `into` what is shared behind `link`, or what `choose` picks of it: an
    async function of the offer that returns True, or the ids of the items to take.

    `previews`, (items) -> ids, turns on x-preview (§11.5): if the other peer has it too, `choose`
    finds in the offer's `previews` a list of (id, (picture, bytes) or a reason).

    It never raises for what the other peer did. The result holds `items`, `cancelled`, and where
    they apply `delivery_id`, `declined` and `error`.

    One attempt. The next one into this folder goes on with the delivery of one that did not bring
    everything, or with `delivery`. If the other peer offers another delivery then, the person may
    have these files already: the error is `another_delivery` and nothing was taken, until the
    person says yes with `accept_new`.
    """
    fetching = Fetching(peer, link.peer, link.token, into, delivery)
    fetching.accept_new, fetching.choose, fetching.previews_of = accept_new, choose, previews
    conn = control = streams = others = None
    closing = frames.DONE

    async def work():
        nonlocal conn, control, streams, others
        reachable = await links.reachable(link, route.POLICIES[peer.route_policy])
        conn = await peer._connect(reachable, frames.ALPN)
        control = Control(await conn.open_bi())
        ours = hello.ours(about, peer.route_policy, peer.compress, peer.small_batch)
        ours["capabilities"] += capability.metadata(peer.metadata)  # who fetches decides (§11.4)
        if previews:
            ours["capabilities"] = [*ours["capabilities"], capability.X_PREVIEW]
        negotiated = await greet(conn, control, ours)
        control.greeted(negotiated)
        if negotiated.has("multi_transfer"):
            async with one_of(Session(peer, conn, control, negotiated, True, takes=False)) as s:
                await s.run_fetching(fetching)
            return
        others, streams = asyncio.create_task(refuse_others(conn)), Streams(conn)
        transfer = secrets.token_hex(16)
        await fetching.run(conn, control, streams, negotiated, True, transfer)

    try:
        closing = await fetching.attempt(work())
    finally:
        if others:
            others.cancel()
        if streams:
            streams.drop()
        if control:
            control.drop()
        if conn:
            conn.close(closing, b"")
    return fetching.out


class Fetching:
    """One attempt at one share, and in `out` how it ended."""

    def __init__(self, peer, holder, token, into, delivery=None):
        self.peer, self.holder, self.token, self.into = peer, holder, token, Path(into).resolve()
        self.key = [holder, token, str(self.into), "v2"]
        before = peer.store.read("fetches", self.key)
        self.wanted = delivery or (before[-1]["delivery"] if before else None)
        self.out: dict = {"items": [], "cancelled": False}
        self.accept_new, self.choose, self.previews_of = False, None, None
        self.wishes = Stops()  # what stops only this one

    async def attempt(self, work) -> int:
        """Does `work`, and notes why it failed. Returns the code that ends its connection."""
        try:
            await work
        except Malformed as e:
            self.out["error"] = f"broken protocol: {e}"
            return frames.PROTOCOL_ERROR
        except Declined as e:
            self.out["declined"] = e.reason
        except (Unsupported, ValueError) as e:
            self.out["error"] = str(e)
        except (Lost, iroh.IrohError):
            self.out["error"] = "connection_lost"
        return frames.DONE

    async def run(self, conn, control, streams, negotiated, initiator, transfer):
        asking, out = Serving(self.peer, conn, control, streams), self.out
        asking.into, asking.ask, asking.previews_of = self.into, self.choose, self.previews_of
        asking.wishes = wishes = self.peer.hears(self.wishes)
        asking.paired = self.peer.trust.paired(self.holder)
        asking.initiator = initiator
        asking.agreed(negotiated)
        who, offer = await race(
            offer=self._ask(conn, control, negotiated, initiator, transfer),
            cancelled=self.peer.stopped(asking.paired),
            wished=wishes.until(lambda: wishes.halt() == "cancel"),
            timeout=asyncio.sleep(frames.WAIT),
        )
        if who in ("cancelled", "wished"):
            # The end of the stream says it: no `cancel` could name a transfer yet (§6.9).
            out["cancelled"] = True
        elif who == "timeout":
            out["error"] = who
        else:
            await _take(asking, offer, out, self.key, None if self.accept_new else self.wanted)

    async def _ask(self, conn, control, negotiated, initiator, transfer) -> dict:
        """Asks for the share, and returns the `offer`, or its first page."""
        # Before anything is said: without its proof it would be another request (§4.4).
        if not negotiated.has("fetch"):
            raise Unsupported("the other peer does not support fetching, so this can't be opened")
        request = {"type": "fetch", "transfer_id": transfer}
        request |= {"delivery_id": self.wanted} if self.wanted else {}
        if self.token:
            negotiated.require("token")
            challenge, stream = negotiated.theirs["challenge"], await control.number()
            between = self.holder, self.peer.id, initiator, stream
            request["auth"] = token.auth(self.token, challenge, *between, request)
        if not await route.reached(conn, route.PAYLOAD_PATH, negotiated.routes.payload_on):
            raise Unsupported(NO_ROUTE)
        await control.say(request)
        while True:
            message = await control.hear()
            if message.get("transfer_id") != transfer:
                raise Malformed("another transfer")
            if message["type"] == "decline":
                raise Declined(message["reason"])
            first = "auth" not in message and not message.get("page_index")
            if message["type"] == "offer" and first:
                return message
            if message["type"] != "progress":  # its person is being asked
                raise Malformed("not an answer to a fetch")


async def _take(asking, page, out, key, wanted):
    """Receives what `page` starts to offer, and notes in `out` how that ended. `wanted`: the only
    delivery that may come."""
    peer, transfer = asking.peer, page["transfer_id"]
    delivery, store = page.get("delivery_id", transfer), peer.store
    offer, reason = page, None
    if wanted and delivery != wanted:
        store.remove("fetches", key)
        reason, out["error"] = "user_declined", OTHER
    else:
        out["delivery_id"] = delivery
        store.append("fetches", key, {"delivery": delivery})
        if "manifest" in page:
            offer, reason = await asking._pages(page)
        if offer:
            asking.control.lists = False
            try:
                reason = await asking._offer(offer)
            finally:
                out["items"] = _ends(asking, offer, delivery)
                out["cancelled"] = asking.stops.halt() == "cancel"
                if out["items"] and all(i["status"] in shared.FINAL for i in out["items"]):
                    store.remove("fetches", key)
        if not reason:
            # Neither a result nor a no: the other peer took its offer back.
            out["cancelled"] = out["cancelled"] or asking.results is None
            return
        out["declined"], out["items"] = reason, []
        if reason == "delivery_conflict":
            store.remove("fetches", key)
    await asking.control.say({"type": "decline", "transfer_id": transfer, "reason": reason})
    if asking.negotiated.has("multi_transfer"):
        return
    await asking.control.finish()
    with suppress(TimeoutError, Lost, Malformed):  # it must arrive before the connection goes
        async with asyncio.timeout(5):
            while True:
                await asking.control.hear()


def _ends(asking, offer, delivery) -> list[dict]:
    """How each item ended, also when the sender could not hear it any more."""
    ends = {i["id"]: i for i in asking.results or ()}
    if asking.results is None:
        known, ends = asking.peer._remembered(asking.from_id, delivery)
        if not known:
            return []  # nothing was taken yet
    missing = {"status": "failed", "reason": "not_received"}
    return [{"id": i["id"], "path": i["path"], **ends.get(i["id"], missing)} for i in offer["items"]]
