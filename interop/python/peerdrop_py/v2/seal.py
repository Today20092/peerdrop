"""Local sealing and opening (§11.11). No network operation or publication."""

import base64
import os
import re
from typing import NamedTuple

from blake3 import blake3
from cryptography.exceptions import InvalidTag, UnsupportedAlgorithm
from cryptography.hazmat.primitives import hashes, hpke
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey, X25519PublicKey
from cryptography.hazmat.primitives.ciphers.aead import AESGCMSIV
from cryptography.hazmat.primitives.kdf.hkdf import HKDF

from . import hold
from .hold import Invalid

B = 1 << 20
TAG = 16
PROOF = b"peerdrop x-peerdrop-hold proof v1\0"


def _suite():
    return hpke.Suite(hpke.KEM.X25519, hpke.KDF.HKDF_SHA256, hpke.AEAD.CHACHA20_POLY1305)


def usable(key):
    if not key:
        return False
    try:
        AESGCMSIV(bytes(32))
        _suite().encrypt(b"", X25519PublicKey.from_public_bytes(bytes.fromhex(key)))
    except (ValueError, UnsupportedAlgorithm):
        return False
    return True


def count(size):
    if not hold._integer(size) or size > B * 2**32:
        raise Invalid("length")
    return max(1, (size + B - 1) // B)


def sealed_bytes(size):
    return size + TAG * count(size)


def original(z):
    if not hold._integer(z) or z < TAG:
        raise Invalid("length")
    n = (z + B + TAG - 1) // (B + TAG)
    size = z - n * TAG
    if n > 2**32 or sealed_bytes(size) != z:
        raise Invalid("length")
    return size


def _label(word):
    return b"peerdrop x-peerdrop-hold " + word + b" v1\0"


def _l(raw):
    return len(raw).to_bytes(2) + raw


def _u(n):
    return n.to_bytes(8)


def _digest(data):
    return blake3(data).digest()


class Item(NamedTuple):
    delivery_id: str
    item_id: str
    name: str
    modified_ms: int | None

    def encode(self):
        if not hold._id(self.delivery_id) or not hold._id(self.item_id):
            raise Invalid("id")
        if self.modified_ms is not None and not hold._integer(self.modified_ms):
            raise Invalid("time")
        name = self.name.encode()
        if not 1 <= len(name) <= 255 or name in (b".", b"..") or re.search(rb"^[A-Za-z]:|[\\/\x00-\x1f\x7f]", name):
            raise Invalid("name")
        return (
            _l(self.delivery_id.encode())
            + _l(self.item_id.encode())
            + _l(name)
            + bytes([self.modified_ms is not None])
            + _u(self.modified_ms or 0)
        )


class Snapshot(NamedTuple):
    """The app guarantees an immutable, reopenable version for the lifetime of the placement."""

    version: str
    item: Item

    def describe(self, source):
        self.item.encode()
        if not self.version:
            raise Invalid("version")
        stat = os.fstat(source.fileno())
        return dict(
            version=self.version,
            item=self.item._asdict(),
            size=stat.st_size,
            time=stat.st_mtime_ns,
            device=stat.st_dev,
            inode=stat.st_ino,
        )


class Context(NamedTuple):
    holder: str
    hold_id: str
    upload_id: str
    sealed_bytes: int
    expires_at_ms: int
    permission: dict

    def digest(self, p):
        original(self.sealed_bytes)
        if (
            not hold._peer(self.holder)
            or not hold._id(self.hold_id)
            or not hold._id(self.upload_id)
            or not hold._integer(self.expires_at_ms)
            or self.expires_at_ms > p.expires_at_ms
            or self.holder in (p.sender, p.recipient)
            or p.holder not in ("any", self.holder)
            or self.sealed_bytes > p.max_sealed_bytes
            or not p.seal_key
        ):
            raise Invalid("placement")
        return _digest(
            _label(b"placement")
            + bytes.fromhex(p.sender + self.holder + p.recipient)
            + _l(self.hold_id.encode())
            + _l(self.upload_id.encode())
            + _u(self.sealed_bytes)
            + _u(self.expires_at_ms)
            + _l(base64.urlsafe_b64decode(self.permission["body"] + "==="))
            + bytes.fromhex(self.permission["sig"])
        )


def _segment(secret, c, size, i, data, *, opening=False):
    n = count(size)
    if not 0 <= i < n or len(data) != min(B, size - i * B) + (TAG if opening else 0):
        raise Invalid("segment")
    aad = _label(b"segment") + c + _u(size) + _u(n) + _u(i) + bytes([i == n - 1])
    material = HKDF(hashes.SHA256(), 44, c, aad).derive(secret)
    cipher = AESGCMSIV(material[:32])
    return (cipher.decrypt if opening else cipher.encrypt)(material[32:], data, aad)


def _read(file, size):
    data = file.read(size)
    if len(data) != size:
        raise Invalid("short file")
    return data


def _write(file, data):
    if file.write(data) != len(data):
        raise OSError("short write")


def _info(c, t):
    return _digest(_label(b"envelope") + c + t)


def _copy(segments, output):
    while True:
        try:
            segment = next(segments)
        except StopIteration as done:
            return done.value
        _write(output, segment)


def _seal(seed, ctx, p, secret, source, output, item, *, at=None, previous=None):
    return _copy(_segments(seed, ctx, p, secret, source, item, at=at, previous=previous), output)


def _segments(seed, ctx, p, secret, source, item, *, at=None, previous=None):
    """A seek yields only that segment. Evidence needs the entire stream."""
    c = ctx.digest(p)
    size = original(ctx.sealed_bytes)
    m, t = blake3(), blake3()
    if at is not None and not 0 <= at < count(size):
        raise Invalid("index")
    source.seek(0 if at is None else at * B)
    for i in range(count(size)) if at is None else (at,):
        data = _read(source, min(B, size - i * B))
        segment = _segment(secret, c, size, i, data)
        yield segment
        m.update(data)
        t.update(segment)
    if at is not None:
        return None
    if source.read(1):
        raise Invalid("trailing bytes")
    if previous:
        verified = verify(p.recipient, ctx.holder, ctx.hold_id, p.sender, ctx.permission, previous)
        if (verified.ctx, verified.t) != (ctx, t.digest()):
            raise Invalid("changed file")
        return previous
    record = secret + _u(size) + m.digest() + item.encode()
    key = X25519PublicKey.from_public_bytes(bytes.fromhex(p.seal_key))
    e = _suite().encrypt(record.ljust(512, b"\0"), key, _info(c, t.digest()))
    fields = dict(
        upload_id=ctx.upload_id,
        sealed_bytes=ctx.sealed_bytes,
        expires_at_ms=ctx.expires_at_ms,
        context_blake3=c.hex(),
        sealed_blake3=t.hexdigest(),
        envelope_blake3=_digest(e).hex(),
    )
    return dict(envelope=base64.b64encode(e).decode(), proof=hold._sign(seed, PROOF, fields))


class Verified(NamedTuple):
    ctx: Context
    p: hold.Permission
    c: bytes
    t: bytes
    envelope: bytes


def verify(recipient, holder, hold_id, sender, permission, evidence):
    """Clock-free, after admission. H must also compare ctx, T and length with its own reservation and file."""
    p = hold.read_permission(permission, recipient)
    if p.sender != sender:
        raise Invalid("sender")
    if not isinstance(evidence, dict):
        raise Invalid("evidence")
    fields = hold._open(evidence.get("proof"), p.sender, PROOF)
    if not fields.keys() >= {"upload_id", "sealed_bytes", "expires_at_ms"}:
        raise Invalid("proof")
    ctx = Context(holder, hold_id, fields["upload_id"], fields["sealed_bytes"], fields["expires_at_ms"], permission)
    c = ctx.digest(p)
    text = evidence.get("envelope")
    if not isinstance(text, str) or len(text) != 748 or not hold._digest(fields.get("sealed_blake3")):
        raise Invalid("evidence")
    try:
        e = base64.b64decode(text, validate=True)
    except ValueError:
        raise Invalid("envelope") from None
    if (
        len(e) != 560
        or base64.b64encode(e).decode() != text
        or fields.get("envelope_blake3") != _digest(e).hex()
        or fields.get("context_blake3") != c.hex()
    ):
        raise Invalid("binding")
    return Verified(ctx, p, c, bytes.fromhex(fields["sealed_blake3"]), e)


def check(recipient, sender, reserved: Context, evidence, size, digest):
    """Holder check against the local reservation and actual stored bytes."""
    v = verify(recipient, reserved.holder, reserved.hold_id, sender, reserved.permission, evidence)
    if v.ctx != reserved or size != reserved.sealed_bytes or digest != v.t.hex() or not usable(v.p.seal_key):
        raise Invalid("stored file")


def _unpack(record, size):
    if len(record) != 512 or record[32:40] != _u(size):
        raise Invalid("size")
    pos = 72
    strings = []
    for _ in range(3):
        n = int.from_bytes(record[pos : pos + 2])
        pos += 2
        strings.append(record[pos : pos + n].decode())
        pos += n
    if pos + 9 > 512 or record[pos] > 1:
        raise Invalid("metadata")
    item = Item(strings[0], strings[1], strings[2], int.from_bytes(record[pos + 1 : pos + 9]) if record[pos] else None)
    if record[72:] != item.encode().ljust(440, b"\0"):
        raise Invalid("metadata")
    return item


def open_envelope(verified, private) -> tuple[bytes, bytes, Item]:
    """The file secret, which never goes to the disk, the digest of the original file, and the item."""
    try:
        key = X25519PrivateKey.from_private_bytes(private)
        record = _suite().decrypt(verified.envelope, key, _info(verified.c, verified.t))
        return record[:32], record[40:72], _unpack(record, original(verified.ctx.sealed_bytes))
    except (ValueError, InvalidTag):
        raise Invalid("sealed file") from None


def open_segment(secret, verified, i, raw) -> bytes:
    try:
        return _segment(secret, verified.c, original(verified.ctx.sealed_bytes), i, raw, opening=True)
    except InvalidTag:
        raise Invalid("sealed file") from None


def _open(verified, private, source, partial):
    """Write only to a fresh, private partial. The caller discards it on any error."""
    secret, expected, item = open_envelope(verified, private)
    size = original(verified.ctx.sealed_bytes)
    m, t = blake3(), blake3()
    for i in range(count(size)):
        raw = _read(source, min(B, size - i * B) + TAG)
        t.update(raw)
        data = open_segment(secret, verified, i, raw)
        m.update(data)
        _write(partial, data)
    if source.read(1) or t.digest() != verified.t or m.digest() != expected:
        raise Invalid("digest")
    return item
