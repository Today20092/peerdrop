# /// script
# requires-python = ">=3.11"
# dependencies = ["cryptography==51.0.1"]
# ///
"""Writes `bindings-draft.json`: the vectors of extensions/lan-bindings.md, which is a draft.

It follows that page and shares no code with any implementation. Run it with
`uv run docs/protocol/fixtures/generate_bindings.py`.
"""

import json
import pathlib
import struct
from datetime import UTC, datetime

from cryptography import x509
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

HERE = pathlib.Path(__file__).parent
DATA, FIN, RESET, STOP, CREDIT, STREAMS, CLOSE, PING = range(8)
MOST = 16_384
ALL = 2**32 - 1


def frame(kind, stream, body=b"", length=None):
    return struct.pack(">BIH", kind, stream, len(body) if length is None else length) + body


def number(kind, stream, value):
    return frame(kind, stream, struct.pack(">I", value))


def sent(*parts):
    """Bytes, or how many full frames of zeros on which stream: `(stream, times)`."""
    return [
        {"hex": frame(DATA, p[0], length=MOST).hex(), "zeros": MOST, "times": p[1]}
        if isinstance(p, tuple)
        else {"hex": p.hex(), "zeros": 0, "times": 1}
        for p in parts
    ]


def good(name, parts, streams, answer=b""):
    return {"name": name, "send": sent(*parts), "streams": streams, "answer_hex": answer.hex()}


def bad(name, *parts):
    return {"name": name, "send": sent(*parts)}


def certificate(seed):
    key = Ed25519PrivateKey.from_private_bytes(seed)
    name = x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME, "any")])
    made = x509.CertificateBuilder(name, name, key.public_key(), 1)
    made = made.not_valid_before(datetime(2000, 1, 1, tzinfo=UTC)).not_valid_after(datetime(2001, 1, 1, tzinfo=UTC))
    return {
        "name": "expired, with any name: only the key counts",
        "peer_id": key.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw).hex(),
        "certificate_hex": made.sign(key, None).public_bytes(Encoding.DER).hex(),
    }


def pair(name, places):
    return {"name": name, "message": {"type": "x-pair", "x-lan-tcp": places}}


def streams(**ends):
    return {name.lstrip("_"): value for name, value in ends.items()}


hello = frame(DATA, 0, b"hello")
VECTORS = {
    "about": "Draft, not part of v2.0. Each case is what an initiator sends to a fresh acceptor that reads "
    "nothing and answers nothing by itself: `hex`, then that many zero bytes, all of it `times` times. `streams` is what each stream then holds, and how it ended. "
    "A case of `refused` makes the acceptor close with code 1. `pairing` is `x-pair` with `x-lan-tcp`, for a peer that "
    "has `lan-tcp`. `user_data` is what mDNS says, and the port for TCP in it.",
    "certificates": [certificate(bytes(range(32)))],
    "pairing": {
        "valid": [
            pair("two addresses", ["192.0.2.7:4000", "[2001:db8::1]:4000"]),
            pair("it listens nowhere now", []),
            pair("16 addresses", [f"192.0.2.{n}:4000" for n in range(16)]),
        ],
        "malformed": [
            pair("17 addresses", [f"192.0.2.{n}:4000" for n in range(17)]),
            pair("no port", ["192.0.2.7"]),
            pair("port 0", ["192.0.2.7:0"]),
            pair("a host name", ["nas.example:4000"]),
            pair("a zone", ["[fe80::1%4]:4000"]),
            pair("no list", "192.0.2.7:4000"),
        ],
    },
    "user_data": [
        {"text": "v=2 rev=ab slot=417 x-lan-tcp=4001", "port": 4001},
        {"text": "v=2 x-lan-tcp=65535 later=1", "port": 65535},
        *({"text": f"v=2 rev=ab{end}", "port": None}
          for end in ("", " x-lan-tcp=", " x-lan-tcp=0", " x-lan-tcp=04001", " x-lan-tcp=+4001", " x-lan-tcp=65536")),
    ],
    "accepted": [
        good("a control stream", [hello], streams(_0={"data": "hello", "end": None})),
        good("two frames and an end", [hello, frame(DATA, 0, b"!"), frame(FIN, 0)],
             streams(_0={"data": "hello!", "end": "fin"})),
        good("an end alone", [frame(FIN, 2)], streams(_2={"data": "", "end": "fin"})),
        good("a stream opens those before it", [frame(DATA, 8, b"x")],
             streams(_0={"data": "", "end": None}, _4={"data": "", "end": None}, _8={"data": "x", "end": None})),
        good("a reset drops what nobody read", [hello, number(RESET, 0, 7)], streams(_0={"data": "", "end": 7})),
        good("the last streams that may open", [frame(DATA, 124, b"x"), frame(DATA, 126, b"y")],
             {str(i): {"data": {124: "x", 126: "y"}.get(i, ""), "end": None} for i in range(0, 128, 2)}),
        good("a full window", [(2, 64)], streams(_2={"zeros": 2**20, "end": None})),
        good("words about a stream that is over", [frame(FIN, 0), number(STOP, 0, 3), number(STOP, 0, 3), number(CREDIT, 0, 9)],
             {}, number(RESET, 0, 3)),
        good("quiet words", [frame(PING, 0), number(CREDIT, ALL, 5), number(STREAMS, 0, 1), number(STREAMS, 2, 99)], {}),
    ],
    "refused": [
        bad("an unknown kind", frame(8, 0)),
        bad("data without a byte", frame(DATA, 0)),
        bad("one byte too many in a frame", frame(DATA, 0, length=MOST + 1)),
        bad("an end with a body", frame(FIN, 0, b"x")),
        bad("a short number", frame(CREDIT, 0, b"abc")),
        bad("a long number", frame(RESET, 0, b"abcde")),
        bad("a ping on a stream", frame(PING, 4)),
        bad("a goodbye on a stream", number(CLOSE, 4, 0)),
        bad("data after the end", hello, frame(FIN, 0), hello),
        bad("two ends", frame(FIN, 2), frame(FIN, 2)),
        bad("a reset after the end", frame(FIN, 0), number(RESET, 0, 0)),
        bad("data after a reset", number(RESET, 0, 0), hello),
        bad("a control stream too many", frame(DATA, 128, b"x")),
        bad("a data stream too many", frame(DATA, 130, b"x")),
        bad("a stream of the acceptor that it never opened", frame(DATA, 1, b"x")),
        bad("a stop of the sender's own data stream", frame(DATA, 2, b"x"), number(STOP, 2, 0)),
        bad("credit for the sender's own data stream", frame(DATA, 2, b"x"), number(CREDIT, 2, 1)),
        bad("room for no kind of stream", number(STREAMS, 1, 40)),
        bad("one byte more than the window", (0, 64), frame(DATA, 0, b"x")),
        bad("one byte more than the window of all streams",
            *[(4 * n, 64) for n in range(16)], frame(DATA, 64, b"x")),
    ],
}  # fmt: skip


def text():
    return json.dumps(VECTORS, indent=1, ensure_ascii=True) + "\n"


if __name__ == "__main__":
    (HERE / "bindings-draft.json").write_text(text(), encoding="utf-8", newline="\n")
