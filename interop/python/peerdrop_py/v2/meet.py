"""The exchange that two peers run over control stream 0 after their hellos, to prove to each other
that both know the code (§11.2). Experimental, like the cryptography under it."""

from ..rules import Declined, Malformed, _hex64, _int, _str
from . import capability, frames, pake


def _slot(v):
    if not 1 <= _int(v) <= 999:
        raise Malformed("no slot")
    return v


share = frames.fields({"type": _str, "slot?": _slot, "share": _hex64})
confirm = frames.fields({"type": _str, "mac": _hex64})


async def _hear(control, kind) -> dict:
    message = await control.hear(frames.FIRST_MESSAGE)
    if message["type"] == "decline" and "transfer_id" not in message:
        raise Declined(message["reason"])
    if message["type"] != kind:
        raise Malformed("not expected in a meeting by code")
    return message


async def join(control, codes, me: str, acceptor: str, code, w: bytes) -> str:
    """The initiator's side. Returns the number that the people may compare."""
    if not codes.may_try(w):
        raise ValueError("this code was tried too often, or used already; ask for a new one")
    control.lists = False  # no frame of the exchange is as long as a list (§3.1)
    exchange = pake.Exchange(True, w)
    own = {"type": "x-pake-share", "slot": code.slot, "share": exchange.share.hex()}
    await control.say(own)
    theirs = await _hear(control, "x-pake-share")
    finished = exchange.finish(bytes.fromhex(theirs["share"]), me, acceptor)
    if not finished or "slot" in theirs:
        raise Malformed("no good share")
    await control.say({"type": "x-pake-confirm", "mac": finished.proof.hex()})
    proof = await _hear(control, "x-pake-confirm")
    number = finished.confirm(bytes.fromhex(proof["mac"]))
    if not number:
        raise Malformed("a proof that proves nothing")
    codes.tried_enough(w)
    control.lists = True
    return number


async def answer(control, codes, me: str, negotiated, theirs: dict) -> tuple | None:
    """The acceptor's side, from the initiator's share on: what the code is for, and the number. None
    if the code is wrong, or may not be tried: the other peer does not hear which."""
    if "slot" not in theirs:
        raise Malformed("no slot")
    point = bytes.fromhex(theirs["share"])
    if not pake.good_point(point):  # it costs no guess, and shows nothing about the slot
        raise Malformed("no good share")
    control.lists = False
    admitted = codes.admit(theirs["slot"])
    if not admitted or not negotiated.has(admitted.extension):
        return None
    exchange = pake.Exchange(False, admitted.password)
    finished = exchange.finish(point, negotiated.peer_id, me)
    if not finished:
        raise Malformed("no good share")
    await control.say({"type": "x-pake-share", "share": exchange.share.hex()})
    proof = await control.hear(frames.FIRST_MESSAGE)
    if proof["type"] != "x-pake-confirm":
        raise Malformed("not expected in a meeting by code")
    number = finished.confirm(bytes.fromhex(proof["mac"]))
    # Used up before this side proves anything, and only for one peer.
    if not number or not codes.redeem(admitted):
        return None
    await control.say({"type": "x-pake-confirm", "mac": finished.proof.hex()})
    return admitted.extension, number


def greeting(ours: dict, extension=capability.X_SHORT_CODE) -> dict:
    """A hello of a peer whose person turned the experiment on."""
    return ours | {"capabilities": [*ours["capabilities"], extension]}
