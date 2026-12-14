"""The side that asks for files (§6.9)."""

import asyncio
import secrets
from contextlib import suppress
from pathlib import Path

from iroh import iroh_ffi as iroh

from .. import peer as shared
from ..rules import Declined, Lost, Malformed
from . import frames, hello, route, token
from . import link as links
from .negotiated import NO_ROUTE, Unsupported, greet
from .receive import Serving
from .session import Control, Streams, race, refuse_others

OTHER = "another_delivery"


async def fetch(
    peer, link, into, delivery=None, accept_new=False, choose=None, about=shared.ABOUT
) -> dict:
    """Takes into the folder `into` what is shared behind `link`, or what `choose` picks of it: an
    async function of the offer that returns True, or the ids of the items to take.

    It never raises for what the other peer did. The result holds `items`, `cancelled`, and where
    they apply `delivery_id`, `declined` and `error`.

    One attempt. The next one into this folder goes on with the delivery of one that did not bring
    everything, or with `delivery`. If the other peer offers another delivery then, the person may
    have these files already: the error is `another_delivery` and nothing was taken, until the
    person says yes with `accept_new`.
    """
    into = Path(into).resolve()
    key = [link.peer, link.token, str(into), "v2"]
    before = peer.store.read("fetches", key)
    wanted = delivery or (before[-1]["delivery"] if before else None)
    out = {"items": [], "cancelled": False}
    conn = control = streams = others = None
    closing = frames.DONE
    try:
        reachable = await links.reachable(link, route.POLICIES[peer.route_policy])
        conn = await peer._connect(reachable, frames.ALPN)
        control, streams = Control(await conn.open_bi()), Streams(conn)
        others = asyncio.create_task(refuse_others(conn))
        asking = Serving(peer, conn, control, streams)
        asking.into, asking.ask = into, choose
        asking.paired = peer.trust.paired(link.peer)
        asking.negotiated = await greet(conn, control, hello.ours(about, peer.route_policy))
        asking.limits = asking.negotiated.limits
        control.greeted(asking.negotiated)
        who, offer = await race(
            offer=_ask(peer, conn, control, asking.negotiated, link, wanted),
            cancelled=peer.stopped(asking.paired),
            timeout=asyncio.sleep(frames.ANSWER),
        )
        if who == "cancelled":
            out["cancelled"] = True
        elif who == "timeout":
            out["error"] = who
        else:
            await _take(asking, offer, out, key, wanted if not accept_new else None)
    except Malformed as e:
        closing, out["error"] = frames.PROTOCOL_ERROR, f"broken protocol: {e}"
    except Declined as e:
        out["declined"] = e.reason
    except (Unsupported, ValueError) as e:
        out["error"] = str(e)
    except (Lost, iroh.IrohError):
        out["error"] = "connection_lost"
    finally:
        if others:
            others.cancel()
        if streams:
            streams.drop()
        if control:
            control.drop()
        if conn:
            conn.close(closing, b"")
    return out


async def _ask(peer, conn, control, negotiated, link, wanted) -> dict:
    """Asks for the share, and returns the `offer`, or its first page."""
    # Before anything is said: without its proof it would be another request (§4.4).
    if not negotiated.has("fetch"):
        raise Unsupported("the other peer does not support fetching, so this can't be opened")
    request = {"type": "fetch", "transfer_id": secrets.token_hex(16)}
    request |= {"delivery_id": wanted} if wanted else {}
    if link.token:
        negotiated.require("token")
        challenge = negotiated.theirs["challenge"]
        request["auth"] = token.auth(link.token, challenge, link.peer, peer.id, request)
    if not await route.reached(conn, route.PAYLOAD_PATH, negotiated.routes.payload_on):
        raise Unsupported(NO_ROUTE)
    await control.say(request)
    while True:
        message = await control.hear()
        if message.get("transfer_id") != request["transfer_id"]:
            raise Malformed("another transfer")
        if message["type"] == "decline":
            raise Declined(message["reason"])
        if message["type"] == "offer" and "auth" not in message and not message.get("page_index"):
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
