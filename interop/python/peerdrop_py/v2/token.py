"""Token proofs (§8.2, §8.3). The secret and the issuer's record are v1's."""

import struct

from blake3 import blake3

from .. import rules


def token_id(secret: bytes) -> str:
    return blake3(b"peerdrop/token-id/v2\0" + secret).digest()[:8].hex()


def mac(secret: bytes, challenge, issuer, holder, direction, operation, stream, transfer_id) -> str:
    """`challenge` comes from the issuer's hello. Each side fills in the rest from what it knows
    itself, and never from what a message says about it."""
    parts = [bytes.fromhex(challenge), *(p.encode() for p in (issuer, holder, direction, operation))]
    parts += [struct.pack(">Q", stream), transfer_id.encode()]
    message = b"peerdrop/auth/v2\0" + b"".join(struct.pack(">H", len(p)) + p for p in parts)
    return blake3(message, key=secret).hexdigest()


def of_offer(secret: bytes, challenge, issuer, holder, transfer_id) -> str:
    """The mac of an offer of the peer that connected: the only protected operation so far, on
    the only control stream."""
    return mac(
        secret, challenge, issuer, holder, "initiator_to_acceptor", "offer", 0, transfer_id
    )


def auth(token: str, challenge, issuer, holder, transfer_id) -> dict:
    """The holder's proof for one offer."""
    secret = rules.token_secret(token)
    return {
        "token_id": token_id(secret),
        "mac": of_offer(secret, challenge, issuer, holder, transfer_id),
    }
