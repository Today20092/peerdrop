"""Pairing (§11.3): two people let their devices know each other from now on. The devices first prove
who they are, by spoken code (`meet`) or by a link that one person scanned from the other's screen.
Then each person says yes. Experimental, like the cryptography behind the code."""

import asyncio
from contextlib import asynccontextmanager, suppress

from iroh import iroh_ffi as iroh

from .. import rules
from ..rules import Declined, Lost, Malformed
from . import capability, frames, hello, identity, meet, pake, route, token
from . import link as links
from .negotiated import Unsupported, greet
from .session import Control, race, refuse_others
from .trust import KeyChanged

FOR = capability.X_PAKE_PAIR
NO = {"type": "decline", "reason": "user_declined"}
# What a link's secret proves in `x-pair` (§11.3): §8.3 on stream 0, without a transfer.
PROVEN = {"type": "x-pair", "transfer_id": ""}


@asynccontextmanager
async def _dialled(peer, link):
    reachable = await links.reachable(link, route.POLICIES[peer.route_policy])
    conn = await peer._connect(reachable, frames.ALPN)
    others, control, closing = (
        asyncio.create_task(refuse_others(conn)),
        None,
        frames.DONE,
    )
    try:
        control = Control(await conn.open_bi())
        yield conn, control
    except Malformed:
        closing = frames.PROTOCOL_ERROR
        raise
    except iroh.IrohError as e:
        raise Lost from e
    finally:
        others.cancel()
        if control:
            control.drop()
        conn.close(closing, b"")


async def probe(peer, link) -> dict | None:
    """What the peer behind `link` shows of itself, unproven, or None if it hides (§10.2)."""
    async with _dialled(peer, link) as (_, control):
        await control.say({"type": "probe"})
        answer = await control.hear(frames.FIRST_MESSAGE)
        if answer["type"] not in ("profile", "refused"):
            raise Malformed("no answer to a probe")
        return identity.labels(answer) if answer["type"] == "profile" else None


def _over_tcp(peer) -> bool:
    return getattr(peer.endpoint, "binding", None) == "lan-tcp"


def _yes(peer) -> dict:
    """This side's `x-pair`. With `lan-tcp`, it says where this device listens."""
    at = {"x-lan-tcp": peer.endpoint.bound_sockets()[:16]} if _over_tcp(peer) else {}
    return {"type": "x-pair", **peer.about, **at}


def _where(peer, theirs: dict, seen) -> list[str]:
    """Where to dial the other device from now on: an address means something to one binding alone."""
    said = theirs.get("x-lan-tcp") if _over_tcp(peer) else None
    return list(seen) if said is None else said  # it may say that it listens nowhere


async def _hear(control) -> dict | None:
    """The other side's `x-pair`, once its person decided, or None if that was a no."""
    message = await control.hear(frames.WAIT)
    if message["type"] == "decline" and "transfer_id" not in message:
        return None
    if message["type"] != "x-pair":
        raise Malformed("not expected in a pairing")
    return message


async def pair(peer, link, confirm, code=None) -> dict:
    """Pairs with the peer behind `link`: with the `code` that it shows, or without one if this
    person scanned `link` from its screen. Returns the record that `peer.trust` keeps.

    `confirm(number, fingerprint)` asks this side's person, who compares the number if there is one.
    It returns None for a no, or a dict with `label` and `replace` as in `Trust.pin`. It raises
    `Declined` for a no from either side, and `KeyChanged` if another key has the peer's name: that
    comes only now, so the person sees which device it is, and pairs again if this one replaces it.

    An experiment without an outside review of its cryptography: only a person turns it on.
    """
    w = await asyncio.to_thread(pake.password, FOR, code.text) if code else b""
    async with _dialled(peer, link) as (conn, control):
        ours = meet.greeting(hello.ours(route_policy=peer.route_policy), FOR)
        negotiated = await greet(conn, control, ours)
        negotiated.require(FOR)
        control.greeted(negotiated)
        them, number, ours = negotiated.peer_id, None, _yes(peer)
        if code:
            number = await meet.join(control, peer.codes, peer.id, them, code, w)
        elif link.token:
            # Never without the proof: that would be another request (§4.4).
            if not (challenge := negotiated.theirs.get("challenge")):
                raise Unsupported("the other peer gives nothing to prove the secret of this link with")
            ours["auth"] = token.auth(link.token, challenge, them, peer.id, True, 0, PROVEN)
        control.lists = False
        how = await confirm(number, identity.fingerprint(them))
        if how is None:
            await control.say(NO)
            await control.finish()
            # Gone before the other side read it, it would learn nothing.
            with suppress(TimeoutError):
                async with asyncio.timeout(5):
                    await conn.closed()
            raise Declined("user_declined")
        await control.say(ours)
        message = await control.hear(frames.WAIT)
        if message["type"] == "decline" and "transfer_id" not in message:
            raise Declined(message["reason"])
        if message["type"] != "x-pair":
            raise Malformed("not expected in a pairing")
        name = identity.labels(message).get("device_name", "")
        return peer.trust.pin(them, _where(peer, message, link.addrs), name, **how)


async def answer(peer, conn, control, number, theirs=None, challenge=None):
    """The acceptor's side, once the other peer proved what it has to. `theirs` is its `x-pair`, if
    that came already, and `challenge` the one in this side's hello. With a proof in `theirs`, the
    request has `proves(token)`: whether the other peer knows that link's secret. A secret for one
    pairing is the app's to use up in one step with that check, before its yes."""
    control.lists = False
    from_id = conn.remote_id().to_bytes().hex()
    if number:
        peer.report({"event": "pairing", "from": from_id, "number": number})
    if not theirs and not (theirs := await _hear(control)):
        return conn.close(frames.DONE, b"")  # it waits for that
    claims = identity.labels(theirs)
    name = claims.get("device_name", "")
    request = {
        "peer": from_id, "fingerprint": identity.fingerprint(from_id), "claims": claims,
        "number": number, "key_changed": peer.trust.key_changed(name, from_id),
    }  # fmt: skip
    if (auth := theirs.get("auth")) and challenge:

        def proves(link_token: str) -> bool:
            mine = token.auth(link_token, challenge, peer.id, from_id, True, 0, PROVEN)
            return rules.same_mac(mine["mac"], auth["mac"])

        request["proves"] = proves
    try:
        # Only the app can tell a right proof in `auth`, so without a code it is a stranger.
        with peer._places.prompt(not (number or peer.trust.paired(from_id))):
            who, said = await race(no=_hear(control), said=peer.confirm(request), late=asyncio.sleep(frames.ANSWER))
    except Declined as busy:
        return await control.say({"type": "decline", "reason": busy.reason})
    if who == "late":
        return await control.say({"type": "decline", "reason": "no_answer"})
    if who == "no":
        if said:
            raise Malformed("a second x-pair")
        return conn.close(frames.DONE, b"")
    if said is None:
        return await control.say(NO)
    addrs = [p.remote_addr for p in conn.paths() if p.is_ip]
    try:
        record = peer.trust.pin(from_id, _where(peer, theirs, addrs), name, **said)
    except KeyChanged:
        return await control.say({"type": "decline", "reason": "unauthorized"})
    peer.let_in(conn)
    peer.report({"event": "paired", "from": from_id, "label": record["label"]})
    await control.say(_yes(peer))
