"""Giving a permission to use a holder, and taking it back (§11.11): the messages of `x-peerdrop-hold`,
and what the recipient and the sender keep.

An experiment, off unless a person turns it on with `Peer.holding`.
"""

import json
import re
import secrets
import time
from typing import NamedTuple

from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey

from ..rules import _int
from . import frames, hold, seal
from .code import Records, patient, whole
from .frames import Malformed
from .offer import _bool, _from

TYPE = "x-peerdrop-hold"
ANY = "any"
ROOM = 32  # live permissions of one recipient that a sender keeps, so also the most that it gets
NAMED = ROOM // 2 - 1  # holders for one sender: with `any`, the newest and the one before it fit the room
REMEMBERED = 64  # ids of one recipient that were taken back
HOUR, DAY = 3_600_000, 86_400_000
KEPT = 30 * DAY  # a result, after the deadline of its placement
NOES = 3  # of the person to one sender within a day: then a day of quiet
REFUSED = 64  # files of one sender that the person refused, each for as long as a copy can last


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
    "hold_id?": _form(ID), "upload_id?": _form(ID), "pickup_id?": _form(ID), "sender?": _form(PEER), "recipient?": _form(PEER),
    "sealed_bytes?": _positive, "reserve_until_ms?": _int, "expires_at_ms?": _int,
    "permission?": frames.fields({"body": _text, "sig": _text}),
    "proof?": frames.fields({"body": _text, "sig": _text}),
    "result?": frames.fields({"body": _text, "sig": _text}),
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
    _forgot = 0  # when `forget` last looked

    # --- The recipient ---

    @whole
    def _given(self, now) -> tuple[dict[str, Choice], list[dict]]:
        record = self._read("given") or {"choices": {}, "permissions": []}
        choices = {s: Choice(**c | {"holders": tuple(c["holders"])}) for s, c in record["choices"].items()}
        permissions = [p for p in record["permissions"] if p["expires_at_ms"] > now]
        if len(permissions) != len(record["permissions"]) or any(
            not p["ended"] and p.get("seal_key") and not p.get("private") for p in permissions
        ):
            self._keep(choices, permissions)
        return choices, permissions

    @whole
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

    @whole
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

    @whole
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

    @whole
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

    @whole
    def settled(self, request: dict, reply: dict | None) -> bool:
        """Whether `sender` did what `request` asks. Any other reply counts as none."""
        op = request["op"]
        if not reply or (reply["op"], reply.get("state")) != (op, {"allow": "stored", "revoke": "revoked"}[op]):
            return False
        if op == "revoke":
            choices, permissions = self._given(now_ms())
            self._keep(choices, [p for p in permissions if p["permission_id"] != request["permission_id"]])
        return True

    def admits(self, holder: str, findable: bool, now) -> bool:
        """Whether a live permission lets this holder in, also one that the person does not know."""
        _, permissions = self._given(now)
        return any(not p["ended"] and p["holder"] in (holder, ANY if findable else holder) for p in permissions)

    @staticmethod
    def _name(sender: str, hold_id: str) -> str:
        return "accepted-" + seal._digest((sender + hold_id).encode()).hex()

    def result(self, sender: str, hold_id: str) -> dict | None:
        """What this recipient signed about this placement."""
        return (self._read(self._name(sender, hold_id)) or {}).get("result")

    def _binding(self, verified):
        """The name of the record of this placement, and what it has. Invalid if it is of another one."""
        ctx = verified.ctx
        name = self._name(verified.p.sender, ctx.hold_id)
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

    @whole
    def bind(self, verified, now, **original):
        """Before the first `accept`: ties the pair to this placement. `original`: the `delivery` and
        `item` that it is a copy of, and the `blake3` of that file. Invalid if it is over."""
        name, record = self._binding(verified)
        if "result" in record:
            raise hold.Invalid("over")
        if self._opening_key(verified, now) is None:
            raise hold.Invalid("withdrawn")
        self._bind(name, record | original, now)

    def _bind(self, name, record, now):
        # At most once an hour, as it reads the record of each.
        if not (self.folder / f"{name}.json").exists() and not self._forgot <= now < self._forgot + HOUR:
            self.forget(now)
        self._write(name, record)

    @whole
    def settle(self, seed: bytes, verified, outcome: str, now, *, again=False) -> dict:
        """The signed result of this placement, on disk before it returns: `outcome`, unless there is
        one already. `again`: the person said no to another copy of it, which counts once."""
        name, record = self._binding(verified)
        if "result" not in record:
            ctx, p = verified.ctx, verified.p
            # Another process may have signed and forgotten it while we checked the file.
            if outcome == "saved":
                if "delivery" not in record and record["deadline"] <= self._forgotten():
                    raise hold.Invalid("forgotten")
            else:
                withdrawn = self._opening_key(verified, now) is None
                if withdrawn != (outcome == "withdrawn"):
                    raise hold.Invalid("authority changed")
            held = {"hold_id": ctx.hold_id, "recipient": p.recipient, "sender": p.sender}
            record["result"] = hold.sign_result(seed, outcome, now or 0, **held, sealed_blake3=verified.t.hex())
            if outcome == "declined" and not again:  # first: a crash in between counts one too many, and not too few
                noes = (self._read(f"declined-{p.sender}") or {"at": []})["at"]
                noes = [at for at in noes if at <= now + hold.MAX_AHEAD_MS]  # not from a clock that was ahead
                self._write(f"declined-{p.sender}", {"at": [*noes, now][-NOES:]})
            self._bind(name, record, now)
        return record["result"]

    def _refused(self, sender: str, now) -> dict[str, int]:
        files = (self._read(f"refused-{sender}") or {"files": {}})["files"]
        return {file: until for file, until in files.items() if now < until}

    def has_refused(self, sender: str, delivery: str, item: str, now) -> bool:
        """Whether the person said no to this file, whichever way it came. `item`: its `item_digest`."""
        return f"{delivery} {item}" in self._refused(sender, now)

    def note_answer(self, sender: str, delivery: str, item: str, yes: bool, now=None):
        """Remembers a no of the person for every copy of this file, or that they took it after all. Only
        of a sender that may use a holder."""
        now = now_ms() if now is None else now
        file = f"{delivery} {item}"
        # A record is replaced whole. Skip the lock for unrelated offers, then check again under it.
        name = f"refused-{sender}" if yes else "given"
        try:
            record = json.loads(patient(lambda: (self.folder / f"{name}.json").read_text("utf-8")))
        except FileNotFoundError:
            return
        if yes:
            if record["files"].get(file, 0) <= now:
                return
        elif sender not in record["choices"]:
            return
        with self.lock:
            files = self._refused(sender, now)
            known = files.pop(file, None)
            if not yes and sender in self._given(now)[0]:
                files[file] = now + KEPT
            elif not known:
                return
            self._write(f"refused-{sender}", {"files": dict([*files.items()][-REFUSED:])})

    def declined_out(self, sender: str, now) -> bool:
        """Whether the person said no to this sender too often lately."""
        at = (self._read(f"declined-{sender}") or {"at": []})["at"]
        # The clock can move back between refusals.
        if len(at) != NOES:
            return False
        latest = max(at)
        return latest - min(at) < DAY and latest <= now + hold.MAX_AHEAD_MS and now - at[-1] < DAY

    @whole
    def forget(self, now=None):
        """Removes the record of each placement 30 days after its deadline.

        shortcut: reads them all, some milliseconds for each; index the deadlines if a store ever
        keeps thousands.
        """
        now = now_ms() if now is None else now
        if not now:
            return
        self._forgot = now
        old, before = {}, self._forgotten()
        for file in self.folder.glob("accepted-*.json"):
            if record := self._read(file.stem):
                if record["deadline"] + KEPT <= now:
                    old[file] = record["deadline"]
        # First, so that a crash leaves no pair forgotten without it.
        if (latest := max(old.values(), default=0)) > before:
            self._write("forgotten", {"deadline": latest})
        for file in old:
            file.unlink(missing_ok=True)

    @whole
    def _forgotten(self) -> int:
        """The latest deadline among the placements that it forgot. Invalid if it can't be read."""
        try:
            deadline = json.loads((self.folder / "forgotten.json").read_text("utf-8"))["deadline"]
        except FileNotFoundError:
            return 0
        except (ValueError, KeyError, TypeError) as e:
            raise hold.Invalid("clock") from e
        if not hold._integer(deadline) or not deadline:
            raise hold.Invalid("clock")
        return deadline

    def _opening_key(self, verified, now):
        """The private key for this envelope, None if the permission is not live here. Invalid if it
        would not cover the placement now either way."""
        ctx, p = verified.ctx, verified.p
        # Before the latest forgotten deadline a corrected clock could reopen a pair.
        if not hold._integer(now) or not now or now < self._forgotten():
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
        if result := self._binding(v)[1].get("result"):
            return result
        if not allowed(v) or not seal.usable(v.p.seal_key):
            raise hold.Invalid("policy")
        now = clock()
        with self.lock:
            # A policy callback can itself record a decision. Recheck before writing.
            if result := self._binding(v)[1].get("result"):
                return result
            key = self._opening_key(v, now)
            if key is None or decline:
                return self.settle(seed, v, "withdrawn" if key is None else "declined", now)
            self.bind(v, now)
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

    @whole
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
