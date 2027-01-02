"""The side that a `fetch` asks for files (§6.9), and what it counts (§8.4)."""

import asyncio
import secrets

from .. import peer as shared
from .. import rules
from ..rules import Declined, Lost, Malformed
from . import capability, frames, messages, route
from .offer import contradicts_itself

TURN = 40  # seconds that an attempt waits for an earlier one
KEPT = 500  # deliveries, beside those that a token still needs


async def answer(serving, fetch) -> bool:
    """Offers what `fetch` asks for, and sends what the other peer takes. False if that took
    nothing. It raises `Declined` for what this side refuses."""
    from . import send  # it needs all of `peer`, which needs this module

    peer, holder = serving.peer, serving.from_id
    token, record = await serving._check_proof(fetch) if "auth" in fetch else (None, None)
    serving.paired = paired = peer.trust.paired(holder)
    # A pairing gives access to no share (§11.3).
    # Nor does a spoken code, which invites an offer alone (§11.2).
    if not token and not (peer.shared and await peer.open_to(holder, serving.conn, unlisted=shared.NO_PATH)):
        raise Declined("unauthorized")
    # Nobody opens files that have no way to go (§5.2).
    routes = serving.negotiated.routes
    if not await route.reached(serving.conn, route.CONTROL_PATH, routes.payload_on):
        raise Declined("route_policy")
    target, text = (record["target"], record["text"]) if record else (str(peer.shared), None)
    left_out = []
    keep = capability.metadata(peer.metadata)
    try:
        items, sources = await asyncio.to_thread(send.gather, [target], text, None, keep, left_out)
    except (OSError, ValueError):
        raise Declined("internal") from None
    if contradicts_itself(items):
        raise Declined("internal")
    # The delivery asked for goes on if it was this peer's, of this share, and no file came, went or
    # changed. If not, it may not hear of it.
    place = shared.short_hash("share", target, bool(token))
    marks = {i["id"]: [rules.item_digest(i), i.get("blake3")] for i in items}
    delivery, store = fetch.get("delivery_id"), peer.store
    known = store.read("given", [holder, delivery])[:1] if delivery else []
    if not (known and len(known[0]["items"]) == len(marks) and peer._same_delivery(known[0], place, marks)):  # fmt: skip
        known, delivery = [], secrets.token_hex(16)
    if known:  # the receiver may then fetch only what it lacks (§7.4)
        try:
            await asyncio.to_thread(send.add_digests, items, sources)
        except OSError:
            raise Declined("internal") from None
    transfer = fetch["transfer_id"]
    offer = {"type": "offer", "transfer_id": transfer, "delivery_id": delivery, "items": items}
    sending = send.Sending(peer, offer, sources, retry=bool(known))
    sending.conn, sending.control = serving.conn, serving.control
    sending.negotiated, sending.paired, sending.token = serving.negotiated, paired, token
    sending.left_out = [str(path) for path in left_out]
    sending.leave_out()
    # Never sent to a peer that would read it as malformed (§4.4).
    if not all(serving.negotiated.has(name) for name in messages.needs(offer)):
        raise Declined("unsupported")
    # Both said so, and its own person turned it on (§11.5).
    if serving.negotiated.has(capability.X_PREVIEW) and peer.previews:
        sending.previews = serving.previews
    try:
        await sending.lay_out()
    except ValueError:
        raise Declined("too_large") from None
    # One attempt at a delivery runs at a time (§9.4).
    lock = peer._lock(holder, delivery, kind="given")
    try:
        async with asyncio.timeout(TURN):
            await lock.acquire()
    except TimeoutError:
        raise Declined("busy") from None
    try:
        # They may have ended, or the token run out, while this read the files and waited.
        if reason := shared.Ways(peer, token, paired).ended():
            raise Declined(reason)
        if token:
            peer._admit(record, "fetch")
        with peer._use(token, record, holder, delivery, items) as sending.spend:
            if token:
                peer.let_in(serving.conn)
            if not known:
                # Already now, and not with the `accept`: that may get lost, and the receiver then
                # comes back for this delivery.
                _remember(peer, holder, delivery, {"place": place, "items": marks})
            return await _run(sending, holder)
    finally:
        lock.release()


async def _run(sending, holder) -> bool:
    try:
        await sending.run()
    except Declined as e:
        sending.declined = e.reason
        return False
    except Malformed as e:
        sending.error = f"broken protocol: {e}"
        raise
    except Lost:
        sending.error = "connection_lost"
    finally:
        sending.peer.report({"event": "shared", "to": holder, **sending.report()})
    if not sending.negotiated.has("multi_transfer"):
        # The file sender ends a session with one transfer (§4.2).
        await sending.control.finish()
        sending.conn.close(frames.DONE, b"")
    return True


def _remember(peer, holder, delivery, first):
    store = peer.store
    store.append("given", [holder, delivery], first)
    # A spent use needs its delivery for as long as the token exists.
    uses = [line["use"] for token in store.all("tokens") for line in token[1:] if "use" in line]
    store.prune("given", KEPT, {store.file("given", use) for use in uses})
