"""SPAKE2 over edwards25519 as in RFC 9382, and the number that two people compare (§11.2).

Experimental. Nobody outside this project has reviewed it, so nothing may use it unless a person
turned it on. The curve is libsodium's, through PyNaCl. Python cannot wipe secrets from memory.
"""

import hashlib
import hmac
import secrets
import struct

from blake3 import blake3
from nacl import bindings as curve
from nacl.exceptions import CryptoError

# What the initiator and the acceptor add their password to.
M = bytes.fromhex("d048032c6ea0b6d697ddc2e86bda85a33adac920f1bf18e1b0c6d166a5cecdaf")
N = bytes.fromhex("d3bfb518f44f3430f29d0c92af503865a1ed3281dc69b35dd868ba85f886c4ab")
AAD = b"peerdrop/pake/v2"
COFACTOR = (8).to_bytes(32, "little")


def password(extension: str, code: str) -> bytes:
    """The number `w` that a code stands for, little-endian. It takes 32 MiB and about a tenth of a
    second. `extension` keeps codes for one purpose from working for another."""
    salt = b"peerdrop/pake/v2\0" + extension.encode()
    long = hashlib.scrypt(code.encode(), salt=salt, n=2**15, r=8, p=1, maxmem=2**26, dklen=64)
    return curve.crypto_core_ed25519_scalar_reduce(long)


def good_point(share: bytes) -> bool:
    """In its one right spelling, in the subgroup of the base point, and not of a small order."""
    return curve.crypto_core_ed25519_is_valid_point(share)


class Exchange:
    """One side of one exchange. It is good for one answer. The initiator is A in the RFC."""

    def __init__(self, initiator: bool, w: bytes, secret: bytes | None = None):
        self.initiator, self._w = initiator, w
        # `secret` is only for test vectors.
        self._x = secret or curve.crypto_core_ed25519_scalar_reduce(secrets.token_bytes(64))
        blind = curve.crypto_scalarmult_ed25519_noclamp(w, M if initiator else N)
        own = curve.crypto_scalarmult_ed25519_base_noclamp(self._x)
        self.share = curve.crypto_core_ed25519_add(own, blind)

    def finish(self, theirs: bytes, initiator_id: str, acceptor_id: str) -> "Unconfirmed | None":
        """None if the other side sent no good point, or one that cancels the exchange out."""
        shared = self._shared(theirs)
        if shared is None:
            return None
        share_a, share_b = (self.share, theirs) if self.initiator else (theirs, self.share)
        a, b = initiator_id.encode(), acceptor_id.encode()
        ke, confirm_a, confirm_b = schedule(a, b, share_a, share_b, shared, self._w[::-1], AAD)
        own, other = (confirm_a, confirm_b) if self.initiator else (confirm_b, confirm_a)
        return Unconfirmed(own, other, number(ke, initiator_id, acceptor_id))

    def _shared(self, theirs):
        if not good_point(theirs):
            return None
        try:
            blind = curve.crypto_scalarmult_ed25519_noclamp(self._w, N if self.initiator else M)
            point = curve.crypto_core_ed25519_sub(theirs, blind)
            point = curve.crypto_scalarmult_ed25519_noclamp(self._x, point)
            return curve.crypto_scalarmult_ed25519_noclamp(COFACTOR, point)
        except CryptoError:  # the identity
            return None


class Unconfirmed:
    """A finished exchange. Whether the other side knew the code shows only in its proof, and
    nothing but this side's `proof` is for use before that."""

    def __init__(self, own: bytes, expected: bytes, number: str):
        self.proof, self._expected, self._number = own, expected, number

    def confirm(self, theirs: bytes) -> str | None:
        """The number people compare, if `theirs` proves that the other side knew the code."""
        return self._number if hmac.compare_digest(self._expected, theirs) else None


def schedule(a, b, share_a, share_b, k, w, aad) -> tuple[bytes, bytes, bytes]:
    """`Ke` and both confirmations: RFC 9382, §3.3 and §4. `w` is big-endian."""
    transcript = b"".join(struct.pack("<Q", len(x)) + x for x in (a, b, share_a, share_b, k, w))
    digest = hashlib.sha256(transcript).digest()
    ke, ka = digest[:16], digest[16:]
    # HKDF (RFC 5869) without a salt. One block is all that is needed.
    extracted = hmac.digest(bytes(32), ka, "sha256")
    keys = hmac.digest(extracted, b"ConfirmationKeys" + aad + b"\x01", "sha256")
    return ke, hmac.digest(keys[:16], transcript, "sha256"), hmac.digest(keys[16:], transcript, "sha256")


def number(ke: bytes, one: str, other: str) -> str:
    """It comes from `Ke`: RFC 9382 keeps `Ka` and what is made of it for the confirmation alone."""
    fields = (ke, *(i.encode() for i in sorted((one, other))))
    parts = b"".join(len(f).to_bytes(2, "big") + f for f in fields)
    hasher, at = blake3(b"peerdrop/sas/v2\0" + parts), 0
    while True:
        word = int.from_bytes(hasher.digest(length=4, seek=at), "big")
        at += 4
        # The words above are no whole round of a million, and would favour the low numbers.
        if word < 4_294_000_000:
            return f"{word // 1000 % 1000:03}-{word % 1000:03}"
