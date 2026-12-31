"""Holding on a chosen device (§11.11), `x-peerdrop-hold`: permissions, results and sender proofs.

An experiment, off unless a person turns it on. Nothing here opens a connection or holds a file.
"""

import base64
import binascii
import json
import re
from typing import NamedTuple

from nacl.bindings import crypto_core_ed25519_add
from nacl.exceptions import CryptoError
from nacl.signing import SigningKey, VerifyKey

from .frames import Malformed, parse

PERMISSION = b"peerdrop x-peerdrop-hold permission v1\0"
RESULT = b"peerdrop x-peerdrop-hold result v1\0"
MAX_BODY = 512
MAX_LIFE_MS = 7_776_000_000
MAX_AHEAD_MS = 600_000
MAX_INT = 2**53 - 1
OUTCOMES = ("saved", "declined", "withdrawn")

_P = 2**255 - 19
_IDENTITY = b"\x01" + bytes(31)
_HEX = re.compile(r"[0-9a-f]{64}")
_SIG = re.compile(r"[0-9a-f]{128}")
_ID = re.compile(r"[A-Za-z0-9_-]{1,64}")
_BODY = re.compile(r"[A-Za-z0-9_-]+")


class Invalid(ValueError):
    """A statement that this peer does not take, or would not sign."""


class Permission(NamedTuple):
    permission_id: str
    recipient: str
    sender: str
    holder: str  # a peer id, or "any"
    max_sealed_bytes: int
    signed_ms: int
    expires_at_ms: int
    seal_key: str | None = None

    def allows(self, sender: str, holder: str, sealed_bytes: int, now_ms: int) -> bool:
        """Whether it covers this placement now. Whether the recipient took it back is in its own records."""
        return (
            sender == self.sender
            and holder not in (self.sender, self.recipient)
            and self.holder in ("any", holder)
            and sealed_bytes <= self.max_sealed_bytes
            and self.signed_ms <= now_ms + MAX_AHEAD_MS
            and now_ms < self.expires_at_ms
        )


def _text(form):
    def check(value) -> bool:
        return isinstance(value, str) and form.fullmatch(value) is not None

    return check


def _integer(value) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and 0 <= value <= MAX_INT


_peer, _digest, _id = _text(_HEX), _text(_HEX), _text(_ID)


def _point(raw: bytes) -> None:
    """Rule 2: the shortest encoding of a point, and not one of the eight of small order."""
    if int.from_bytes(raw, "little") & (2**255 - 1) >= _P:
        raise Invalid("point")
    for _ in range(3):
        raw = crypto_core_ed25519_add(raw, raw)
    if raw == _IDENTITY:
        raise Invalid("small order")


def _open(statement, signer: str, label: bytes) -> dict:
    """The fields of the body, if `signer` signed them under `label`."""
    if not isinstance(statement, dict) or not _peer(signer):
        raise Invalid("statement")
    text, sig = statement.get("body"), statement.get("sig")
    if not isinstance(text, str) or not _BODY.fullmatch(text) or not isinstance(sig, str) or not _SIG.fullmatch(sig):
        raise Invalid("form")
    try:
        raw = base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))
    except binascii.Error:
        raise Invalid("base64url") from None
    if base64.urlsafe_b64encode(raw).rstrip(b"=").decode() != text or len(raw) > MAX_BODY:
        raise Invalid("base64url or length")
    key, signature = bytes.fromhex(signer), bytes.fromhex(sig)
    try:
        _point(key)
        _point(signature[:32])
        VerifyKey(key).verify(label + raw, signature)  # libsodium refuses an S that is not reduced
    except (CryptoError, RuntimeError):
        raise Invalid("signature") from None
    try:
        body = parse(raw)
    except Malformed:
        raise Invalid("body") from None
    if getattr(body, "twice", ()):
        raise Invalid("a field twice")
    if not all(value is None or isinstance(value, str) or _integer(value) for value in body.values()):
        raise Invalid("a value that is neither text nor an integer")
    return body


def _sign(secret_seed: bytes, label: bytes, body: dict) -> dict:
    raw = json.dumps(body, separators=(",", ":"), ensure_ascii=False).encode()
    return {
        "body": base64.urlsafe_b64encode(raw).rstrip(b"=").decode(),
        "sig": SigningKey(secret_seed).sign(label + raw).signature.hex(),
    }


def _public(secret_seed: bytes) -> str:
    return SigningKey(secret_seed).verify_key.encode().hex()


def read_permission(statement, recipient: str) -> Permission:
    """The permission, if `recipient` signed it. Ask `allows` before anything is done under it."""
    body = _open(statement, recipient, PERMISSION)
    if "seal_key" in body and not _digest(body["seal_key"]):
        raise Invalid("seal_key")
    if not body.keys() >= set(Permission._fields) - {"seal_key"}:
        raise Invalid("a field is missing")
    got = Permission(**{name: body[name] for name in Permission._fields if name in body})
    if not _id(got.permission_id) or got.recipient != recipient or not _peer(got.sender):
        raise Invalid("ids")
    if got.holder != "any" and not _peer(got.holder):
        raise Invalid("holder")
    if len({got.recipient, got.sender, got.holder}) != 3:
        raise Invalid("one peer twice")
    if not all(_integer(n) for n in (got.max_sealed_bytes, got.signed_ms, got.expires_at_ms)):
        raise Invalid("numbers")
    if got.max_sealed_bytes < 1 or not got.signed_ms < got.expires_at_ms <= got.signed_ms + MAX_LIFE_MS:
        raise Invalid("size or time")
    return got


def sign_permission(secret_seed: bytes, permission: Permission) -> dict:
    statement = _sign(secret_seed, PERMISSION, {k: v for k, v in permission._asdict().items() if v is not None})
    read_permission(statement, _public(secret_seed))
    return statement


def read_result(statement, *, hold_id: str, recipient: str, sender: str, sealed_blake3: str) -> str:
    """What `recipient` said about exactly this held file. Invalid is no result, and the send stays open."""
    body = _open(statement, recipient, RESULT)
    held = {"hold_id": hold_id, "recipient": recipient, "sender": sender, "sealed_blake3": sealed_blake3}
    if not _id(hold_id) or not _peer(sender) or not _digest(sealed_blake3):
        raise Invalid("held")
    if any(body.get(name) != value for name, value in held.items()):
        raise Invalid("another file")
    if not _integer(body.get("signed_ms")) or body.get("outcome") not in OUTCOMES:
        raise Invalid("time or outcome")
    return body["outcome"]


def outcome(statement) -> str:
    """What a result says that `read_result` took before."""
    return parse(base64.urlsafe_b64decode(statement["body"] + "==="))["outcome"]


def sign_result(secret_seed: bytes, outcome: str, now_ms: int, **held: str) -> dict:
    """`held` is what `read_result` takes. Store the result before it is sent, and never sign two for one file."""
    if held["recipient"] != _public(secret_seed):
        raise Invalid("another recipient")
    body = {name: held[name] for name in ("hold_id", "recipient", "sender", "sealed_blake3")}
    statement = _sign(secret_seed, RESULT, body | {"outcome": outcome, "signed_ms": now_ms})
    read_result(statement, **held)
    return statement
