"""Who is at the other end of a TLS connection: its Ed25519 key, in a certificate that only carries it."""

from datetime import UTC, datetime

from cryptography import x509
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat


class PeerId:
    """A peer's key, with the one call of iroh's `EndpointId` that sessions use."""

    def __init__(self, key: bytes):
        self._key = key

    def to_bytes(self) -> bytes:
        return self._key

    def __str__(self):
        return self._key.hex()

    def __eq__(self, other):
        return isinstance(other, PeerId) and self._key == other._key

    def __hash__(self):
        return hash(self._key)


def raw(key: Ed25519PublicKey) -> bytes:
    return key.public_bytes(Encoding.Raw, PublicFormat.Raw)


def certificate(key: Ed25519PrivateKey) -> x509.Certificate:
    """Signed by itself. Nobody reads its name or its dates."""
    name = x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME, "peerdrop")])
    made = x509.CertificateBuilder(name, name, key.public_key(), x509.random_serial_number())
    dates = datetime(2000, 1, 1, tzinfo=UTC), datetime(2049, 12, 31, tzinfo=UTC)
    return made.not_valid_before(dates[0]).not_valid_after(dates[1]).sign(key, None)


def peer_id(certificate: x509.Certificate | None) -> PeerId:
    """The TLS handshake proved that the peer holds this key. A ValueError if it is of another kind."""
    key = certificate and certificate.public_key()
    if not isinstance(key, Ed25519PublicKey):
        raise ValueError("the other peer showed no Ed25519 key")
    return PeerId(raw(key))
