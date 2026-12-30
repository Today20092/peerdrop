# /// script
# requires-python = ">=3.11"
# dependencies = ["blake3==1.0.12"]
# ///
"""Writes the PeerDrop test vectors next to this file.

It follows peerdrop-v1.md and shares no code with the Rust library, so the two
check each other. Run it with `uv run docs/protocol/fixtures/generate.py`.
"""

import base64
import json
import pathlib
import struct

from blake3 import blake3

HERE = pathlib.Path(__file__).parent
ID = "0194f1c2-8a7b-7e10-9c3d-123456789abc"
A = "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6"
B = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
CHALLENGE = bytes(range(32)).hex()
DIGEST = blake3(b"hello").hexdigest()
UNKNOWN = 2**64 - 1


def write(name, about, cases):
    text = json.dumps({"about": about, **cases}, indent=1, ensure_ascii=True)
    (HERE / name).write_text(text + "\n", encoding="utf-8", newline="\n")


def noise(size):
    """Bytes that differ everywhere: the BLAKE3 output stream of nothing."""
    return blake3(b"").digest(length=size)


def frame(payload):
    return (struct.pack(">I", len(payload)) + payload).hex()


def compact(message):
    return json.dumps(message, separators=(",", ":"), ensure_ascii=False).encode()


# --- control messages (§3.1, §3.2) -------------------------------------------

hello = {
    "type": "hello",
    "protocol": 1,
    "app": "example/1.0",
    "device_name": "Büro",
    "device_kind": "cli",
    "capabilities": ["text", "resume", "fetch", "token", "delivery"],
    "challenge": CHALLENGE,
}
items = [
    {"id": "1", "kind": "file", "path": "a/b.txt", "size": 5, "blake3": DIGEST, "modified_ms": 1700000000000},
    {"id": "2", "kind": "dir", "path": "a/empty"},
    {"id": "3", "kind": "text", "text": "hi", "mime": "text/plain"},
    {"id": "4", "kind": "file", "path": "pipe"},
]
offer = {
    "type": "offer",
    "protocol": 1,
    "transfer_id": ID,
    "delivery_id": "d-1",
    "sender": {"app": "example/1.0", "device_name": "Büro", "device_kind": "cli"},
    "items": items,
}
auth = {"token_id": "0011223344556677", "mac": "ab" * 32}


def ended(**more):
    return [{"id": "1", **more}]


def edited(**change):
    return {k: v for k, v in {**offer, **change}.items() if v is not None}


def one(**change):
    item = {k: v for k, v in {**items[0], **change}.items() if v is not None}
    return edited(items=[item])


valid = [
    ("probe", {"type": "probe"}),
    (
        "profile",
        {
            "type": "profile",
            "app": "example/1.0",
            "device_name": "Büro",
            "device_kind": "cli",
            "protocol": 1,
            "capabilities": ["text"],
        },
    ),
    ("refused", {"type": "refused", "reason": "not_discoverable"}),
    ("hello", hello),
    ("hello that says nothing of itself", {"type": "hello", "protocol": 1, "capabilities": []}),
    ("offer of a file, a folder, a text and a stream", offer),
    ("offer with a token proof", {**offer, "auth": auth}),
    ("offer without delivery_id and sender", edited(delivery_id=None, sender=None)),
    (
        "accept that chooses and resumes",
        {
            "type": "accept",
            "transfer_id": ID,
            "items": [{"id": "1", "offset": 3, "prefix_blake3": blake3(b"hel").hexdigest()}, {"id": "2"}],
        },
    ),
    ("decline", {"type": "decline", "transfer_id": ID, "reason": "user_declined"}),
    ("decline of a fetch", {"type": "decline", "reason": "token_expired"}),
    ("fetch", {"type": "fetch", "protocol": 1, "auth": auth}),
    ("fetch that carries a delivery on", {"type": "fetch", "protocol": 1, "auth": auth, "delivery_id": "d-1"}),
    ("cancel", {"type": "cancel", "transfer_id": ID}),
    (
        "complete",
        {
            "type": "complete",
            "transfer_id": ID,
            "items": ended(status="saved") + [{"id": "2", "status": "failed", "reason": "hash_mismatch"}],
        },
    ),
    ("delivery_check", {"type": "delivery_check", "delivery_id": "d-1"}),
    (
        "delivery_status ended",
        {"type": "delivery_status", "delivery_id": "d-1", "state": "ended", "items": ended(status="received")},
    ),
    ("delivery_status unknown", {"type": "delivery_status", "delivery_id": "d-1", "state": "unknown"}),
    ("the largest integer", one(size=2**53 - 1)),
]
# Read the second as the first: what a peer does not know falls back.
same_as = [
    (
        "an unknown field is ignored",
        {"type": "cancel", "transfer_id": ID, "new": {"deep": [1]}},
        {"type": "cancel", "transfer_id": ID},
    ),
    (
        "an unknown status is failed",
        {"type": "complete", "transfer_id": ID, "items": ended(status="melted")},
        {"type": "complete", "transfer_id": ID, "items": ended(status="failed")},
    ),
    (
        "an unknown item reason is not_saved",
        {"type": "complete", "transfer_id": ID, "items": ended(status="failed", reason="gremlins")},
        {"type": "complete", "transfer_id": ID, "items": ended(status="failed", reason="not_saved")},
    ),
    (
        "an unknown decline reason is internal",
        {"type": "decline", "transfer_id": ID, "reason": "bored"},
        {"type": "decline", "transfer_id": ID, "reason": "internal"},
    ),
]
malformed = [
    ("not JSON", b"not json!"),
    ("not an object", b"[]"),
    ("not UTF-8", b'{"type":"cancel","transfer_id":"\xff"}'),
    ("no type", compact({"transfer_id": ID})),
    ("an unknown type", compact({"type": "future"})),
    ("a missing field", compact({"type": "cancel"})),
    ("no items", compact(edited(items=[]))),
    ("two items with one id", compact(edited(items=[items[0], {**items[1], "id": "1"}]))),
    ("an item id with a space", compact(one(id="a b"))),
    ("an item id of 65 characters", compact(one(id="a" * 65))),
    ("an empty transfer id", compact(edited(transfer_id=""))),
    ("a transfer id that climbs", compact(edited(transfer_id="../x"))),
    ("a delivery_check whose id climbs", compact({"type": "delivery_check", "delivery_id": "../x"})),
    ("a fetch whose delivery id is empty", compact({"type": "fetch", "protocol": 1, "auth": auth, "delivery_id": ""})),
    ("an integer over 2^53 - 1", compact(one(size=2**53))),
    ("a negative size", compact(one(size=-1))),
    ("a file without a path", compact(one(path=None))),
    ("a digest in upper case", compact(one(blake3=DIGEST.upper()))),
]
write(
    "control.json",
    "Control frames (§3.1, §3.2). `valid`: the frame decodes to `message`. `same_as`: it reads like `message`. "
    "`malformed`: the receiver closes the connection. `frame_hex` is the length and the payload. "
    "Your own encoder may order the fields another way.",
    {
        "limits": [
            {"name": "offer, accept, complete and delivery_status", "largest_length": 2097152},
            {"name": "every other message", "largest_length": 65536},
        ],
        "largest_text": 65536,
        "valid": [{"name": n, "message": m, "frame_hex": frame(compact(m))} for n, m in valid],
        "same_as": [{"name": n, "message": as_, "frame_hex": frame(compact(m))} for n, m, as_ in same_as],
        "malformed": [{"name": n, "frame_hex": frame(p)} for n, p in malformed],
    },
)

# --- data streams (§3.3) -----------------------------------------------------


def stream(whole, offset=0, flags=0, known=True, trailer=None, body=None, magic=b"PDD1", item="1"):
    body = whole[offset:] if body is None else body
    length = len(whole) - offset if known else UNKNOWN
    head = magic + bytes([flags])
    for text in (ID, item):
        head += struct.pack(">H", len(text)) + text.encode()
    head += struct.pack(">QQ", offset, length)
    return head + body + (blake3(whole).digest() if trailer is None else trailer)


def case(name, whole, result, offered=True, **how):
    made = stream(whole, **how)
    return {
        "name": name,
        "offered_size": len(whole) if offered else None,
        "offset": how.get("offset", 0),
        "stream_hex": made.hex(),
        "whole_hex": whole.hex(),
        "blake3": blake3(whole).hexdigest(),
        "result": result,
    }


long = noise(100)
bad = bytes(32)
write(
    "data.json",
    "Whole data streams (§3.3) for item `1`, from the first header byte to the FIN. The receiver already holds the "
    "first `offset` bytes of `whole_hex`. `result` is the item's status, or the reason it failed. Nothing but `saved` "
    "may give the file its final name.",
    {
        "transfer_id": ID,
        "cases": [
            case("a small file", b"hello", "saved"),
            case("an empty file", b"", "saved"),
            case("a resumed file: the trailer covers all of it", long, "saved", offset=60),
            case("a resumed file that was complete already", long, "saved", offset=100),
            case("an unknown length", long, "saved", offered=False, known=False),
            case("an unknown length, empty", b"", "saved", offered=False, known=False),
            case("an unknown length, shorter than a trailer", long[:31], "saved", offered=False, known=False),
            case("a wrong trailer", b"hello", "hash_mismatch", trailer=bad),
            case("a changed byte", b"hello", "hash_mismatch", body=b"hallo"),
            case(
                "a wrong trailer on an unknown length", long, "hash_mismatch", offered=False, known=False, trailer=bad
            ),
            case("one byte short", b"hello", "not_received", trailer=blake3(b"hello").digest()[:-1]),
            case("one byte after the trailer", b"hello", "not_received", trailer=blake3(b"hello").digest() + b"!"),
            case("flags that are not zero", b"hello", "not_received", flags=1),
            case("a wrong magic", b"hello", "not_received", magic=b"PDD2"),
        ],
        "resume": {
            "about": "prefix_blake3 for the first `offset` bytes of BLAKE3's own output stream over no input, `size` bytes "
            "long. `damaged` is the prefix with bit 0 of the byte at `flip` turned: it must restart from 0.",
            "size": 200000,
            "offset": 150000,
            "prefix_blake3": blake3(noise(200000)[:150000]).hexdigest(),
            "blake3": blake3(noise(200000)).hexdigest(),
            "flip": 70000,
            "damaged": blake3(
                noise(200000)[:70000] + bytes([noise(200000)[70000] ^ 1]) + noise(200000)[70001:150000]
            ).hexdigest(),
        },
    },
)

# --- tokens (§3.4) -----------------------------------------------------------


def lp(data):
    return struct.pack(">H", len(data)) + data


def mac(secret, challenge, issuer, holder, operation):
    text = b"peerdrop/auth/v1\0"
    for part in (challenge, issuer.encode(), holder.encode(), operation.encode()):
        text += lp(part)
    return blake3(text, key=secret).hexdigest()


def b64(data):
    return base64.urlsafe_b64encode(data).decode().rstrip("=")


proofs = []
for secret, operation, issuer, holder in [
    (bytes(range(32)), "offer", A, B),
    (bytes(range(32)), "fetch", A, B),
    (bytes(range(32)), "offer", B, A),
    (bytes([255] * 32), "offer", A, B),
]:
    proofs.append(
        {
            "token": "pdt_" + b64(secret),
            "token_id": blake3(b"peerdrop/token-id/v1\0" + secret).digest()[:8].hex(),
            "challenge": CHALLENGE,
            "issuer_peer_id": issuer,
            "holder_peer_id": holder,
            "operation": operation,
            "mac": mac(secret, bytes.fromhex(CHALLENGE), issuer, holder, operation),
        }
    )
good = "pdt_" + b64(bytes(range(32)))
write(
    "tokens.json",
    "Token ids and proofs (§3.4). Each proof is good only for its own challenge, peers and operation. "
    "`not_tokens` must not parse.",
    {
        "proofs": proofs,
        "not_tokens": ["", "pdt_", good[:-1], good + "A", good[4:], "PDT_" + good[4:], good + "=", good[:-1] + "+"],
    },
)

# --- links (§4.3) ------------------------------------------------------------

relay = "https://relay.example.org./"
r = "https%3A%2F%2Frelay.example.org.%2F"


def link(text, **read):
    base = {"peer": A, "mode": "push", "relays": [], "addrs": [], "token": None}
    return {"link": text, **base, **read}


p = "peerdrop://v1/"
write(
    "links.json",
    "peerdrop:// links (§4.3). `invalid` must be refused.",
    {
        "valid": [
            link(p + A),
            link(p + A + "?m=push"),
            link(
                f"{p}{A}?m=pull&r={r}&a=192.0.2.7%3A4000&a=%5B2001%3Adb8%3A%3A1%5D%3A4000#{good}",
                mode="pull",
                relays=[relay],
                addrs=["192.0.2.7:4000", "[2001:db8::1]:4000"],
                token=good,
            ),
            link(f"{p}{A}?m=push&a=192.0.2.7:4000#{good}", addrs=["192.0.2.7:4000"], token=good),
            link(p + A + "?new=1&m=push"),
        ],
        "invalid": [
            {"name": "another scheme", "link": "https://v1/" + A},
            {"name": "another version", "link": "peerdrop://v9/" + A},
            {"name": "the draft's version", "link": "peerdrop://v0/" + A},
            {"name": "no peer", "link": p},
            {"name": "a short peer", "link": p + A[:-2]},
            {"name": "an unknown mode", "link": p + A + "?m=both"},
            {"name": "a broken token", "link": p + A + "#pdt_x"},
            {"name": "an address without a port", "link": p + A + "?a=192.0.2.7"},
            {"name": "a broken escape", "link": p + A + "?r=%2"},
        ],
    },
)

# --- paths (§3.5) ------------------------------------------------------------

write(
    "paths.json",
    "Item paths (§3.5). A receiver leaves out, or cleans, every path in `refused`. `clash` holds pairs that may not "
    "end up as one file: the second never overwrites the first.",
    {
        "fine": ["a", "a/b.txt", "ä/日本.txt", ".hidden", "a b", "a..b", "x" * 200],
        "refused": [
            "",
            "/a",
            "\\a",
            "a\\b",
            "C:/a",
            "C:a",
            "..",
            "../a",
            "a/../b",
            ".",
            "a/./b",
            "a//b",
            "a/",
            "a\0b",
            "a\nb",
            "a\x7fb",
            "/".join(["x" * 100] * 11),
        ],
        "clash": [["a.txt", "A.TXT"], ["a.txt", "a.txt"]],
    },
)
