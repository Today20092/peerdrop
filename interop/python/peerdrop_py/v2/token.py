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


def of_message(secret: bytes, challenge, issuer, holder, initiator, stream, message) -> str:
    """The mac of an `offer` or a `fetch` that the holder says on the control stream with this
    number (§2.1). `initiator`: whether the holder is the one that connected."""
    way = "initiator_to_acceptor" if initiator else "acceptor_to_initiator"
    ids = message["type"], stream, message["transfer_id"]
    return mac(secret, challenge, issuer, holder, way, *ids)


def auth(token: str, challenge, issuer, holder, initiator, stream, message) -> dict:
    """The holder's proof for one `offer` or `fetch`."""
    secret = rules.token_secret(token)
    return {
        "token_id": token_id(secret),
        "mac": of_message(secret, challenge, issuer, holder, initiator, stream, message),
    }
