"""Giving a permission to use a holder, and taking it back (§11.11): the messages of `x-peerdrop-hold`,
and what the recipient and the sender keep.

An experiment, off unless a person turns it on with `Peer.holding`.
"""

import re
import secrets
import time
from typing import NamedTuple

from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey

from ..rules import _int
from . import frames, hold, seal
from .code import Records
from .frames import Malformed
from .offer import _bool, _from

TYPE = "x-peerdrop-hold"
ANY = "any"
ROOM = 32  # live permissions of one recipient that a sender keeps, so also the most that it gets
NAMED = ROOM // 2 - 1  # holders for one sender: with `any`, the newest and the one before it fit the room
REMEMBERED = 64  # ids of one recipient that were taken back


def now_ms() -> int:
    return time.time_ns() // 1_000_000


def _form(pattern):
    def check(value):
        if not isinstance(value, str) or not re.fullmatch(pattern, value):
            raise Malformed("bad text")
        return value

    return check


def _text(value):
    if not isinstance(value, str):
        raise Malformed("not text")
    return value


def _positive(value):
    if not _int(value):
        raise Malformed("nothing to hold")
    return value


CODE, ID, PEER = r"[a-z0-9_-]{1,64}", r"[A-Za-z0-9_-]{1,64}", r"[0-9a-f]{64}"
message = frames.fields({
    "type": _text, "op": _form(CODE), "state?": _form(CODE), "permission_id?": _form(ID),
    "hold_id?": _form(ID), "upload_id?": _form(ID), "sender?": _form(PEER), "recipient?": _form(PEER),
    "sealed_bytes?": _positive, "reserve_until_ms?": _int, "expires_at_ms?": _int,
    "permission?": frames.fields({"body": _text, "sig": _text}),
    "proof?": frames.fields({"body": _text, "sig": _text}),
    "sealed_blake3?": _form(PEER), "envelope?": _text, "standby?": _bool, "max_rate?": _from(16_384),
})  # fmt: skip


def _said(op, **fields) -> dict:
    return {"type": TYPE, "op": op, **fields}


class Choice(NamedTuple):
    """What a person lets one sender do. `any` is a switch of its own: devices that this peer never
    heard of then learn its peer id, its address and when it is online."""

    holders: tuple[str, ...] = ()
    any: bool = False
    max_sealed_bytes: int = 1
    ends_ms: int | None = None

    def valid(self, me: str, sender: str) -> bool:
        """Whether this peer, `me`, can sign all of it for `sender`, and `sender` has room for it."""
        return (
            all(hold._peer(id) for id in (me, sender, *self.holders))
            and me not in (sender, *self.holders)
            and sender not in self.holders
            and len(self.holders) <= NAMED
            and hold._integer(self.max_sealed_bytes)
            and self.max_sealed_bytes > 0
            and (self.ends_ms is None or hold._integer(self.ends_ms))
        )

    def permits(self, given: dict) -> bool:
        named = self.any if given["holder"] == ANY else given["holder"] in self.holders
        in_time = self.ends_ms is None or given["expires_at_ms"] <= self.ends_ms
        return named and in_time and given["max_sealed_bytes"] <= self.max_sealed_bytes


class Holding(Records):
    """Both sides' records of one home. `given`: every choice and permission of this recipient, in one
    file, so that each act of its person is one stored step. `from-<peer>`: what one recipient gave."""

    kind = "holding"

    # --- The recipient ---

    def _given(self, now) -> tuple[dict[str, Choice], list[dict]]:
        record = self._read("given") or {"choices": {}, "permissions": []}
        choices = {s: Choice(**c | {"holders": tuple(c["holders"])}) for s, c in record["choices"].items()}
        permissions = [p for p in record["permissions"] if p["expires_at_ms"] > now]
        if len(permissions) != len(record["permissions"]) or any(
            not p["ended"] and p.get("seal_key") and not p.get("private") for p in permissions
        ):
            self._keep(choices, permissions)
        return choices, permissions

    def _keep(self, choices, permissions):
        """Marks as ended whatever the choices do not allow any more."""
        for p in permissions:
            choice = choices.get(p["sender"])
            p["ended"] = (
                p["ended"] or not (choice and choice.permits(p)) or bool(p.get("seal_key") and not p.get("private"))
            )
            if p["ended"]:
                p.pop("private", None)
        self._write("given", {"choices": {s: c._asdict() for s, c in choices.items()}, "permissions": permissions})

    def choose(self, me: str, sender: str, choice: Choice | None):
        """What the person of this peer, `me`, lets `sender` do; None turns it off. Every permission that
        allows more has ended when this returns. Then `Session.settle_holding` tells the sender. Invalid,
        with nothing changed, for a choice that no permission could say."""
        if choice and not choice.valid(me, sender):
            raise hold.Invalid("choice")
        choices, permissions = self._given(now_ms())
        choices.pop(sender, None)
        if choice:
            choices[sender] = choice
        self._keep(choices, permissions)

    def end_trust(self, peer: str):
        """The person ended the trust in `peer`, whichever part it had."""
        try:
            choices, permissions = self._given(now_ms())
            if choices or permissions:
                choices.pop(peer, None)
                left = {s: c._replace(holders=tuple(h for h in c.holders if h != peer)) for s, c in choices.items()}
                self._keep(left, permissions)
        finally:
            (self.folder / f"from-{peer}.json").unlink(missing_ok=True)

    def is_permitted(self, permission_id: str, holder: str, unpaired=lambda peer: False) -> bool:
        """Whether this recipient still takes a file from `holder` under it. `unpaired`, such as
        `Trust.revoked`: whether the person ended the trust in a peer."""
        _, permissions = self._given(now_ms())
        return any(
            p["permission_id"] == permission_id
            and not p["ended"]
            and p["holder"] in (ANY, holder)
            and not unpaired(holder)
            and not unpaired(p["sender"])
            for p in permissions
        )

    def due(self, seed: bytes, recipient: str, sender: str, findable: bool, now=None) -> list[dict]:
        """The requests for `sender`: each permission that was taken back, then the newest one for each
        holder, signed and stored here if it is missing or has less than half of the longest life left.
        `findable`: whether the route policy lets a holder that this peer does not know find it."""
        now = now_ms() if now is None else now
        choices, permissions = self._given(now)
        requests = [
            _said("revoke", permission_id=p["permission_id"])
            for p in permissions
            if p["ended"] and p["sender"] == sender
        ]
        choice = choices.get(sender)
        if not choice:
            return requests
        ends = now + hold.MAX_LIFE_MS if choice.ends_ms is None else min(choice.ends_ms, now + hold.MAX_LIFE_MS)
        newest = []
        for holder in (*choice.holders, *([ANY] if choice.any and findable else [])):
            mine = [p for p in permissions if (p["sender"], p["holder"], p["ended"]) == (sender, holder, False)]
            if (not mine or self._is_stale(mine[-1], choice, ends, now)) and ends > now:
                key = X25519PrivateKey.generate()
                made = hold.Permission(
                    secrets.token_urlsafe(16),
                    recipient,
                    sender,
                    holder,
                    choice.max_sealed_bytes,
                    now,
                    ends,
                    key.public_key().public_bytes_raw().hex(),
                )
                signed = hold.sign_permission(seed, made)
                mine.append(
                    made._asdict() | {"ended": False, "private": key.private_bytes_raw().hex(), "signed": signed}
                )
                permissions.append(mine[-1])
                live = [p for p in permissions if p["sender"] == sender and not p["ended"]]
                if len(live) > ROOM:  # ends the oldest that a newer one replaced
                    old = next(p for i, p in enumerate(live) if any(q["holder"] == p["holder"] for q in live[i + 1 :]))
                    old["ended"] = True
                    requests.append(_said("revoke", permission_id=old["permission_id"]))
            newest += mine[-1:]
        self._keep(choices, permissions)
        for p in newest:
            requests.append(_said("allow", permission=p["signed"]))
        return requests

    @staticmethod
    def _is_stale(p, choice, ends, now) -> bool:
        half_over = 2 * (p["expires_at_ms"] - now) < hold.MAX_LIFE_MS
        return (
            not p.get("signed")
            or not p.get("private")
            or p["max_sealed_bytes"] != choice.max_sealed_bytes
            or p["signed_ms"] > now + hold.MAX_AHEAD_MS  # the clock was set back, and no sender takes it
            or half_over
            and p["expires_at_ms"] < ends
        )

    def settled(self, request: dict, reply: dict | None) -> bool:
        """Whether `sender` did what `request` asks. Any other reply counts as none."""
        op = request["op"]
        if not reply or (reply["op"], reply.get("state")) != (op, {"allow": "stored", "revoke": "revoked"}[op]):
            return False
        if op == "revoke":
            choices, permissions = self._given(now_ms())
            self._keep(choices, [p for p in permissions if p["permission_id"] != request["permission_id"]])
        return True

    def _binding(self, verified):
        ctx = verified.ctx
        name = "accepted-" + seal._digest((verified.p.sender + ctx.hold_id).encode()).hex()
        binding = dict(
            holder=ctx.holder,
            permission=ctx.permission,
            context=verified.c.hex(),
            sealed=verified.t.hex(),
            envelope=seal._digest(verified.envelope).hex(),
        )
        saved = self._read(name)
        if saved and saved["binding"] != binding:
            raise hold.Invalid("conflicting placement")
        return name, saved or {"binding": binding, "deadline": ctx.expires_at_ms}

    def _opening_key(self, verified, now):
        ctx, p = verified.ctx, verified.p
        if not hold._integer(now) or not now:
            raise hold.Invalid("clock")
        _, given = self._given(now)
        if now >= ctx.expires_at_ms or not p.allows(p.sender, ctx.holder, ctx.sealed_bytes, now):
            raise hold.Invalid("deadline")
        for entry in given:
            if entry.get("signed") == ctx.permission and not entry["ended"] and entry.get("private"):
                return bytes.fromhex(entry["private"])
        return None

    def stored_result(self, recipient, holder, hold_id, sender, permission, evidence, *, admitted):
        """Recover a lost answer after admission using only public information."""
        if not admitted(holder):
            raise hold.Invalid("admission")
        v = seal.verify(recipient, holder, hold_id, sender, permission, evidence)
        return self._binding(v)[1].get("result")

    def open_file(
        self,
        seed,
        holder,
        hold_id,
        sender,
        permission,
        evidence,
        source,
        partial,
        *,
        admitted,
        allowed,
        clock=now_ms,
        decline=False,
    ):
        """The session checks admission. allowed checks current consent, route, trust and quota.
        Returns a stored result or verified metadata. Only a later save can earn a saved result."""
        if not admitted(holder):
            raise hold.Invalid("admission")
        v = seal.verify(hold._public(seed), holder, hold_id, sender, permission, evidence)
        name, record = self._binding(v)
        if "result" in record:
            return record["result"]
        if not allowed(v) or not seal.usable(v.p.seal_key):
            raise hold.Invalid("policy")
        now = clock()
        # A policy callback can itself record a decision. Recheck before writing.
        name, record = self._binding(v)
        if "result" in record:
            return record["result"]
        key = self._opening_key(v, now)
        if key is None or decline:
            outcome = "withdrawn" if key is None else "declined"
            record["result"] = hold.sign_result(
                seed, outcome, now, hold_id=hold_id, recipient=v.p.recipient, sender=sender, sealed_blake3=v.t.hex()
            )
            self._write(name, record)
            return record["result"]
        self._write(name, record)
        item = seal._open(v, key, source, partial)
        if (
            not admitted(holder)
            or not allowed(v)
            or self._opening_key(v, clock()) != key
            or "result" in self._binding(v)[1]
        ):
            raise hold.Invalid("authority changed")
        return item

    # --- The sender ---

    def usable(self, recipient: str, now=None) -> list[hold.Permission]:
        """What `recipient` gave this peer and has not ended. Ask `allows` of each before a file goes."""
        now = now_ms() if now is None else now
        record = self._read(f"from-{recipient}") or {"permissions": []}
        read = (hold.read_permission(statement, recipient) for statement in record["permissions"])
        return [p for p in read if p.expires_at_ms > now]

    def answer(self, request: dict, me: str, recipient: str, known: bool, now=None) -> dict | None:
        """The reply to `request`, on disk before it returns. None for an op that this peer does not
        know. `known`: whether its person knows the recipient; for any other it stores nothing."""
        now = now_ms() if now is None else now
        op = request["op"]
        if op not in ("allow", "revoke"):
            return None
        needed = {"allow": "permission", "revoke": "permission_id"}[op]
        if needed not in request:
            raise Malformed(f"no {needed}")
        if not known:
            return _said(op, state="denied" if op == "allow" else "revoked")
        name = f"from-{recipient}"
        record = self._read(name) or {"permissions": [], "revoked": []}
        kept = {hold.read_permission(s, recipient).permission_id: s for s in record["permissions"]}
        live = {p.permission_id for p in self.usable(recipient, now)}
        kept = {id: statement for id, statement in kept.items() if id in live}
        revoked = [r for r in record["revoked"] if r["until_ms"] > now]
        if op == "revoke":
            id = request["permission_id"]
            kept.pop(id, None)
            until = now + hold.MAX_LIFE_MS + hold.MAX_AHEAD_MS
            revoked = [*(r for r in revoked if r["id"] != id), {"id": id, "until_ms": until}][-REMEMBERED:]
            self._write(name, {"permissions": list(kept.values()), "revoked": revoked})
            return _said(op, state="revoked")
        statement = request["permission"]
        try:
            new = hold.read_permission(statement, recipient)
        except hold.Invalid:
            return _said(op, state="denied")
        in_time = new.signed_ms <= now + hold.MAX_AHEAD_MS and now < new.expires_at_ms
        taken_back = any(r["id"] == new.permission_id for r in revoked)
        if new.sender != me or not in_time or taken_back:
            return _said(op, state="denied")
        if new.permission_id not in kept:
            if len(kept) >= ROOM:
                return _said(op, state="denied")
            kept[new.permission_id] = statement
            self._write(name, {"permissions": list(kept.values()), "revoked": revoked})
        return _said(op, state="stored" if kept[new.permission_id] == statement else "denied")
