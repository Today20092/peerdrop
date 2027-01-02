# /// script
# requires-python = ">=3.11"
# dependencies = [
#     "blake3==1.0.12",
#     "cryptography==51.0.1",
#     "pynacl==1.6.2",
# ]
# ///
"""Writes the PeerDrop v2 test vectors, the `*-v2.json` files next to this one.

It follows peerdrop-v2.md and shares no code with any implementation. Run it with
`uv run docs/protocol/fixtures/generate_v2.py`. `bao-v2.json` is the exception: the
Rust test `crates/peerdrop/tests/v2_bao.rs` writes it with the bao-tree crate.
"""

import base64
import copy
import hashlib
import hmac
import itertools
import json
import pathlib
import struct
import zlib
from urllib.parse import quote

from blake3 import blake3
from nacl.bindings import crypto_core_ed25519_add, crypto_scalarmult_ed25519_base_noclamp
from nacl.signing import SigningKey

HERE = pathlib.Path(__file__).parent
ID = "0194f1c2-8a7b-7e10-9c3d-123456789abc"
D = "d-1"
A = "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6"
B = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
CHALLENGE = bytes(range(32)).hex()
DIGEST = blake3(b"hello").hexdigest()
MAX_INT = 2**53 - 1
UNKNOWN = 2**64 - 1
CORE = ["multi_transfer", "pause", "bao_ranges", "paged_manifest", "token", "fetch", "delivery"]
FILES = {}

# §11.1 and §11.7. Keep every reservation, even after promotion or retirement.
FILES["experiments-v2.json"] = {
    "version": 1,
    "about": "Offline names for apps. The reserved list includes retired names. It says nothing about what to put in a hello.",
    "reserved": [
        "x-compress-zstd",
        "x-content-reuse",
        "x-exec",
        "x-exec-mode",
        "x-lan-tcp",
        "x-pair",
        "x-pake-confirm",
        "x-pake-pair",
        "x-pake-share",
        "x-peerdrop-hold",
        "x-preview",
        "x-preview_data",
        "x-preview_request",
        "x-relay-list",
        "x-relay-list_entries",
        "x-relay-list_have",
        "x-relay-list_taken",
        "x-relay-seed",
        "x-rendezvous",
        "x-rendezvous_held",
        "x-rendezvous_hint",
        "x-rendezvous_lookup",
        "x-rendezvous_refused",
        "x-rendezvous_register",
        "x-rendezvous_release",
        "x-short-code",
        "x-small-batch",
        "x-striped",
        "x-symlink",
        "x-target",
        "x-text-intent",
        "x-webrtc",
    ],
    "retired": [],
    "app": ["x-a", "x-myapp-presence", "x-app_sync-2", "x-" + "a" * 62],
    "invalid": ["x-", "app", "x-Upper", "x-bad name", "x-é", "x-line\n", "x-" + "a" * 63],
}


def frame(payload):
    return (struct.pack(">I", len(payload)) + payload).hex()


def compact(message):
    return json.dumps(message, separators=(",", ":"), ensure_ascii=False).encode()


def lp(data):
    return struct.pack(">H", len(data)) + data


def change(message, path, value):
    """A copy with one field changed, or removed if `value` is `...`. `path` is like "limits.max_list_bytes"."""
    message = copy.deepcopy(message)
    *parents, last = [int(p) if p.isdigit() else p for p in path.split(".")]
    at = message
    for p in parents:
        at = at[p]
    if value is ...:
        del at[last]
    else:
        at[last] = value
    return message


# --- control messages (§3, §4, §6, §9) ---------------------------------------

LIMITS = {
    "max_control_bytes": (4096, 65536),
    "max_list_bytes": (65536, 2097152),
    "max_items_per_page": (1, 10000),
    "max_total_items": (1, 250000),
    "max_concurrent_streams": (1, 64),
    "max_concurrent_transfers": (1, 16),
    "max_path_bytes": (255, 1024),
    "max_file_bytes": (1, MAX_INT),
    "max_transfer_bytes": (1, MAX_INT),
}
OPTIONAL_LIMITS = ("max_concurrent_transfers", "max_file_bytes", "max_transfer_bytes")
limits = {
    "max_control_bytes": 65536,
    "max_list_bytes": 2097152,
    "max_items_per_page": 10000,
    "max_total_items": 10000,
    "max_concurrent_streams": 4,
    "max_path_bytes": 1024,
}
minimal = {"type": "hello", "protocol": 2, "capabilities": [], "limits": limits, "route_policy": "auto"}
full = {
    "type": "hello",
    "protocol": 2,
    "app": "example",
    "app_version": "1.0",
    "device_name": "Büro",
    "device_kind": "cli",
    "capabilities": CORE,
    "limits": {**limits, "max_total_items": 250000, "max_concurrent_transfers": 4, "max_file_bytes": None},
    "route_policy": "private_only",
    "challenge": CHALLENGE,
}
items = [
    {
        "id": "1",
        "kind": "file",
        "path": "a/b.txt",
        "size": 5,
        "blake3": DIGEST,
        "modified_ms": 1700000000000,
        "mime": "text/plain",
    },
    {"id": "2", "kind": "dir", "path": "a/empty"},
    {"id": "3", "kind": "file", "path": "pipe", "seekable": False},
]
auth = {"token_id": "0011223344556677", "mac": "ab" * 32}
offer = {"type": "offer", "transfer_id": ID, "items": items}


def snapshot(entries):
    """The hashed bytes of §6.5, over entries already in canonical order."""

    def opt(value):
        return b"\0" if value is None else b"\1" + struct.pack(">Q", value)

    out = b"peerdrop/snapshot/v2\0" + struct.pack(">Q", len(entries))
    for e in entries:
        out += lp(e["id"].encode()) + lp(e["kind"].encode()) + lp(e["path"].encode())
        out += opt(e.get("size")) + opt(e.get("modified_ms"))
    return out


tree = [
    {"id": "000001", "kind": "file", "path": "a/b.txt", "size": 5, "modified_ms": 1700000000000},
    {"id": "000002", "kind": "dir", "path": "a/empty"},
    {"id": "000003", "kind": "file", "path": "ä/日本.txt", "size": 0},
]
SNAPSHOT = blake3(snapshot(tree)).hexdigest()
manifest = {"pages": 2, "total_items": 3, "total_bytes": 5, "snapshot_blake3": SNAPSHOT}
page0 = {
    "type": "offer",
    "transfer_id": ID,
    "delivery_id": D,
    "auth": auth,
    "manifest": manifest,
    "page_index": 0,
    "first_item": 0,
    "items": tree[:2],
}
page1 = {"type": "offer", "transfer_id": ID, "page_index": 1, "first_item": 2, "items": tree[2:]}
paging = {"delivery_id": D, "snapshot_blake3": SNAPSHOT, "page_index": 0, "total_pages": 1}
accept = {"type": "accept", "transfer_id": ID, "items": [{"id": "1"}]}
complete = {
    "type": "complete",
    "transfer_id": ID,
    "items": [
        {"id": "1", "status": "saved"},
        {"id": "2", "status": "skipped"},
        {"id": "3", "status": "failed", "reason": "not_received"},
    ],
}
status = {"type": "delivery_status", "delivery_id": D, "state": "ended", "items": [{"id": "1", "status": "saved"}]}
pause = {"type": "pause", "transfer_id": ID, "reason": "user_paused"}
cancel = {"type": "cancel", "transfer_id": ID, "reason": "user_cancelled"}
progress = {
    "type": "progress",
    "transfer_id": ID,
    "items": [{"id": "1", "phase": "transferring", "bytes_done": 4096, "bytes_verified": 0}],
}
ranges = {"type": "range_request", "transfer_id": ID, "item_id": "1", "ranges": [[0, 4], [9, 10]]}
profile = {
    "type": "profile",
    "protocol": 2,
    "app": "example",
    "app_version": "1.0",
    "device_name": "Büro",
    "device_kind": "desktop",
    "capabilities": CORE,
}
nothing = {"delivery_id": None, "auth": None, "manifest": None, "page_index": None, "first_item": None}

valid = [
    ("probe", {"type": "probe"}),
    ("profile", profile),
    ("profile without labels", {"type": "profile", "protocol": 2, "capabilities": []}),
    ("the smallest hello", minimal),
    ("hello with every capability", full),
    ("hello with an experiment and an unknown capability", change(minimal, "capabilities", ["x-preview", "later"])),
    ("an unknown device kind reads as other", {**minimal, "device_kind": "fridge"}),
    (
        "labels at their longest, and an unknown device kind",
        {**minimal, "app": "x" * 256, "device_name": "\u00e9" * 256, "device_kind": "k" * 64},
    ),
    ("offer", offer),
    ("offer with a token and a delivery", {**offer, "delivery_id": D, "auth": auth}),
    (
        "null is the same as leaving out",
        {**offer, **nothing, "items": [{"id": "1", "kind": "file", "path": "a", "size": None, "blake3": None}]},
    ),
    ("an unknown item kind", {**offer, "items": [*items, {"id": "4", "kind": "later", "path": "b"}]}),
    ("a proof of the wrong form is token_invalid, not malformed", {**offer, "auth": {"token_id": "x", "mac": ""}}),
    (
        "a path that breaks the rules loses only that item",
        {**offer, "items": [*items, {"id": "4", "kind": "file", "path": "../x"}]},
    ),
    ("unknown fields are ignored", {**offer, "later": {"a": [1]}}),
    ("unknown fields nested 64 levels deep", {**offer, "later": json.loads("[" * 63 + "]" * 63)}),
    ("the largest integer", {**offer, "items": [{"id": "1", "kind": "file", "path": "a", "size": MAX_INT}]}),
    ("the longest id", {**offer, "transfer_id": "x" * 64}),
    ("offer page 0", page0),
    ("offer page 1", page1),
    ("manifest_ack", {"type": "manifest_ack", "transfer_id": ID, "page_index": 0, "next_item": 2}),
    ("accept", accept),
    (
        "accept from an offset",
        {**accept, "items": [{"id": "1", "offset": 3, "prefix_blake3": blake3(b"hel").hexdigest()}]},
    ),
    ("accept from offset 0", {**accept, "items": [{"id": "1", "offset": 0}]}),
    ("accept ranges", {**accept, "items": [{"id": "1", "ranges": [[0, 1]]}]}),
    ("accept page", {**accept, **paging, "items": [{"id": "000001"}]}),
    ("decline of a hello", {"type": "decline", "reason": "unsupported"}),
    ("fetch", {"type": "fetch", "transfer_id": ID}),
    ("fetch with a token and a delivery", {"type": "fetch", "transfer_id": ID, "delivery_id": D, "auth": auth}),
    ("range_request", ranges),
    ("progress", progress),
    ("progress while a person decides", {"type": "progress", "transfer_id": ID, "phase": "waiting_consent"}),
    ("pause", pause),
    ("pause of some items, one named twice", {**pause, "item_ids": ["1", "3", "1"]}),
    ("cancel", cancel),
    ("cancel of one item", {**cancel, "item_ids": ["2"]}),
    ("complete", complete),
    ("complete page", {**complete, **paging, "items": [{"id": i["id"], "status": "saved"} for i in tree]}),
    ("delivery_check", {"type": "delivery_check", "delivery_id": D}),
    ("delivery_status", status),
    ("delivery_status with an item it cannot prove", {**status, "items": [{"id": "1", "status": "unknown"}]}),
    ("delivery_status page", {**status, **paging, "items": [{"id": i["id"], "status": "saved"} for i in tree]}),
]
# Every code of every registry, and one code this version does not have.
CODES = {
    "decline": [
        "user_declined",
        "no_answer",
        "unauthorized",
        "token_invalid",
        "token_expired",
        "token_used_up",
        "delivery_conflict",
        "manifest_invalid",
        "route_policy",
        "busy",
        "too_large",
        "storage_full",
        "unsupported",
        "internal",
        "later",
    ],
    "cancel": ["user_cancelled", "timeout", "internal", "later"],
    "pause": ["user_paused", "route_policy", "backgrounded", "network_changing", "storage_pressure", "later"],
    "refused": ["not_discoverable", "busy", "later"],
}
for kind, codes in CODES.items():
    ids = {} if kind == "refused" else {"transfer_id": ID}
    valid += [(f"{kind}: {code}", {"type": kind, **ids, "reason": code}) for code in codes]
for code in ["not_received", "hash_mismatch", "storage_full", "too_large", "not_saved", "later"]:
    valid.append((f"failed: {code}", change(complete, "items.2.reason", code)))
for code in ["saved", "received", "paused", "skipped", "cancelled", "later"]:
    valid.append((f"status: {code}", {**complete, "items": [{"id": "1", "status": code}]}))
for code in ["active", "unknown", "later"]:
    valid.append((f"state: {code}", {"type": "delivery_status", "delivery_id": D, "state": code}))
for code in ["verifying_existing", "transferring", "committing", "paused", "later"]:
    valid.append((f"phase: {code}", change(progress, "items.0.phase", code)))
for code in ["auto", "direct_only", "local_only", "private_only"]:
    valid.append((f"route_policy: {code}", {**minimal, "route_policy": code}))

malformed = [
    ("no type", {"transfer_id": ID}),
    ("an unknown type", {"type": "later"}),
    ("the v1 protocol number", {**minimal, "protocol": 1}),
    ("a protocol number as text", {**minimal, "protocol": "2"}),
    ("hello without limits", change(minimal, "limits", ...)),
    ("hello without route_policy", change(minimal, "route_policy", ...)),
    ("null in a required field", {**minimal, "route_policy": None}),
    ("an unknown route policy", {**minimal, "route_policy": "direct"}),
    ("token without a challenge", {**minimal, "capabilities": ["token"]}),
    ("token with a null challenge", {**minimal, "capabilities": ["token"], "challenge": None}),
    ("a short challenge", {**full, "challenge": CHALLENGE[:-2]}),
    ("uppercase hex", {**full, "challenge": CHALLENGE.upper()}),
    ("multi_transfer without its limit", change(full, "limits.max_concurrent_transfers", ...)),
    ("capabilities that are not a list", {**minimal, "capabilities": "fetch"}),
    ("too many capabilities", {**minimal, "capabilities": [f"c{i}" for i in range(65)]}),
    ("a label over 256 characters", {**minimal, "app": "x" * 257}),
    ("a device kind over 64 characters", {**minimal, "device_kind": "k" * 65}),
    ("an offer of nothing", {**offer, "items": []}),
    ("an offer without items", change(offer, "items", ...)),
    ("a bad transfer id", {**offer, "transfer_id": "a b"}),
    ("an empty id", {**offer, "transfer_id": ""}),
    ("an id of 65 characters", {**offer, "transfer_id": "x" * 65}),
    ("an id that ends in a line break", {**offer, "transfer_id": "x\n"}),
    ("an item without a path", change(offer, "items.0.path", ...)),
    ("an item without a kind", change(offer, "items.0.kind", ...)),
    ("a negative size", change(offer, "items.0.size", -1)),
    ("a size over 2^53 - 1", change(offer, "items.0.size", MAX_INT + 1)),
    ("a size with a fraction", change(offer, "items.0.size", 1.5)),
    ("a size that is true", change(offer, "items.0.size", True)),
    ("a short digest", change(offer, "items.0.blake3", DIGEST[:-1])),
    ("auth without mac", {**offer, "auth": {"token_id": "0011223344556677"}}),
    ("page 0 without a manifest", change(page0, "manifest", ...)),
    ("a manifest without page_index", change(page0, "page_index", ...)),
    ("a manifest on page 1", {**page1, "manifest": manifest}),
    ("auth on page 1", {**page1, "auth": auth}),
    ("delivery on page 1", {**page1, "delivery_id": D}),
    ("progress with both forms", {**progress, "phase": "waiting_consent"}),
    ("a page without first_item", change(page1, "first_item", ...)),
    ("a manifest of no pages", change(page0, "manifest.pages", 0)),
    ("a manifest over 250000 items", change(page0, "manifest.total_items", 250001)),
    ("manifest_ack that holds nothing", {"type": "manifest_ack", "transfer_id": ID, "page_index": 0, "next_item": 0}),
    ("an accept of nothing", {**accept, "items": []}),
    ("an offset without its digest", {**accept, "items": [{"id": "1", "offset": 3}]}),
    (
        "an offset and ranges",
        {**accept, "items": [{"id": "1", "offset": 3, "prefix_blake3": DIGEST, "ranges": [[0, 1]]}]},
    ),
    ("no ranges", {**accept, "items": [{"id": "1", "ranges": []}]}),
    ("a range of one number", {**accept, "items": [{"id": "1", "ranges": [[0]]}]}),
    ("a range of three numbers", {**accept, "items": [{"id": "1", "ranges": [[0, 1, 2]]}]}),
    ("too many ranges", {**ranges, "ranges": [[i, i + 1] for i in range(1025)]}),
    ("a result page without total_pages", change({**accept, **paging}, "total_pages", ...)),
    ("a result page without delivery_id", change({**complete, **paging}, "delivery_id", ...)),
    ("a result of no pages", {**complete, **paging, "total_pages": 0}),
    ("decline without a reason", {"type": "decline", "transfer_id": ID}),
    ("a code of the wrong form", {"type": "decline", "transfer_id": ID, "reason": "User declined"}),
    ("fetch without a transfer id", {"type": "fetch"}),
    ("progress of nothing", {"type": "progress", "transfer_id": ID}),
    ("progress with an empty list", {**progress, "items": []}),
    ("progress of 65 items", {**progress, "items": progress["items"] * 65}),
    ("pause of no items", {**pause, "item_ids": []}),
    ("cancel of no items", {**cancel, "item_ids": []}),
    ("pause without a reason", change(pause, "reason", ...)),
    ("complete of nothing", {**complete, "items": []}),
    ("a failure without a reason", change(complete, "items.2.reason", ...)),
    ("unconfirmed on the wire", change(complete, "items.0.status", "unconfirmed")),
    ("unknown in a complete", change(complete, "items.0.status", "unknown")),
    ("unconfirmed in a delivery_status", change(status, "items.0.status", "unconfirmed")),
    ("a default in place of the items", {**change(complete, "items", ...), "default_status": "saved"}),
    ("ended without items", change(status, "items", ...)),
    ("active with items", {**status, "state": "active"}),
]

# Each passes the schema. It breaks a rule that compares fields, or compares the message with `offer`.
offered = {
    "type": "offer",
    "transfer_id": ID,
    "items": [
        {"id": "1", "kind": "file", "path": "a", "size": 40000, "blake3": DIGEST},
        {"id": "2", "kind": "file", "path": "b", "size": 5},
        {"id": "3", "kind": "dir", "path": "c"},
        {"id": "4", "kind": "file", "path": "d"},
        {"id": "5", "kind": "file", "path": "e", "size": 5, "seekable": False},
    ],
}


def asks(*wanted):
    return {"offer": offered, "message": {**accept, "items": list(wanted)}}


def results(*given):
    return {"offer": offered, "message": {**complete, "items": list(given)}}


everything = [{"id": i["id"], "status": "saved"} for i in offered["items"]]
semantic = [
    ("two items with one id", {"message": {**offer, "items": [items[0], {**items[1], "id": "1"}]}}),
    ("page_index not below total_pages", {"message": {**complete, **paging, "page_index": 1}}),
    ("an item accepted twice", asks({"id": "1"}, {"id": "1"})),
    ("an item that was not offered", asks({"id": "9"})),
    ("an offset over the size", asks({"id": "2", "offset": 6, "prefix_blake3": DIGEST})),
    ("an offset in a file of unknown length", asks({"id": "4", "offset": 1, "prefix_blake3": DIGEST})),
    ("an offset in a file that cannot seek", asks({"id": "5", "offset": 1, "prefix_blake3": DIGEST})),
    ("an offset in a directory", asks({"id": "3", "offset": 1, "prefix_blake3": DIGEST})),
    ("ranges of a file without blake3", asks({"id": "2", "ranges": [[0, 1]]})),
    ("a range that is empty", asks({"id": "1", "ranges": [[1, 1]]})),
    ("a range that runs backwards", asks({"id": "1", "ranges": [[2, 1]]})),
    ("ranges that overlap", asks({"id": "1", "ranges": [[0, 2], [1, 3]]})),
    ("ranges out of order", asks({"id": "1", "ranges": [[2, 3], [0, 1]]})),
    ("a range past the end", asks({"id": "1", "ranges": [[2, 4]]})),
    ("a result that is missing", results(*everything[:-1])),
    ("a result given twice", results(*everything, everything[0])),
    ("a result for an item that was not offered", results(*everything, {"id": "9", "status": "saved"})),
]

# Valid with the capability, and what a peer does that has not negotiated it (§4.3).
not_negotiated = [
    ("token", {**offer, "auth": auth}, "token_invalid"),
    ("token", {"type": "fetch", "transfer_id": ID, "auth": auth}, "token_invalid"),
    ("paged_manifest", change(page0, "auth", ...), "malformed"),
    ("paged_manifest", page1, "malformed"),
    ("paged_manifest", {**complete, **paging}, "malformed"),
    ("bao_ranges", {**accept, "items": [{"id": "1", "ranges": [[0, 1]]}]}, "malformed"),
    ("bao_ranges", ranges, "malformed"),
    ("pause", pause, "malformed"),
    ("pause", {**cancel, "item_ids": ["1"]}, "malformed"),
    ("fetch", {"type": "fetch", "transfer_id": ID}, "malformed"),
    ("delivery", {"type": "delivery_check", "delivery_id": D}, "malformed"),
    ("x-exec-mode", {**offer, "items": [{**items[0], "x-exec": True}]}, "malformed"),
    (
        "x-symlink",
        {**offer, "items": [{"id": "1", "kind": "x-symlink", "path": "a/l", "x-target": "b.txt"}]},
        "malformed",
    ),
    ("x-text-intent", {**offer, "items": [{**items[0], "x-text-intent": "text"}]}, "malformed"),
    ("x-exec-mode", {**offer, "items": [{**items[0], "x-exec": False}]}, "malformed"),
]

text = compact(offer)
raw_frames = [
    ("not JSON", b"{"),
    ("an empty payload", b""),
    ("not an object", b"[]"),
    ("bytes after the object", b'{"type":"probe"}x'),
    ("not UTF-8", b'{"type":"probe","later":"\xff"}'),
    ("a byte order mark", b'\xef\xbb\xbf{"type":"probe"}'),
    ("half a surrogate pair", text.replace(b"a/b.txt", b"\\ud800")),
    ("a field given twice", text.replace(b"{", b'{"transfer_id":"t",', 1)),
    ("an integer written with a fraction", text.replace(b'"size":5', b'"size":5.0')),
    ("negative zero", text.replace(b'"size":5', b'"size":-0')),
    ("an integer written with an exponent", text.replace(b'"size":5', b'"size":5e0')),
]
too_long = [
    ("before the limits are known", 4096),
    ("a control message at the lowest limit", 4096),
    ("a control message at the highest limit", 65536),
    ("a list message at the lowest limit", 65536),
    ("a list message at the highest limit", 2097152),
]

FILES["control-v2.json"] = {
    "about": "Control messages (§3 to §9). `valid` messages pass schema/peerdrop-v2.schema.json and `malformed` ones do not. "
    "`semantic` messages pass the schema but are malformed: they break a rule that compares fields, or the message with "
    "`offer`. `not_negotiated` messages are valid only with that capability; `result` is what a peer "
    "without it does. `raw` frames are malformed before any schema sees them. `too_long` gives a length prefix that is refused "
    "before a byte of the payload is read; `allowed` is the limit in force. Field order in a frame is free.",
    "valid": [{"name": n, "message": m, "frame_hex": frame(compact(m))} for n, m in valid],
    "malformed": [{"name": n, "message": m, "frame_hex": frame(compact(m))} for n, m in malformed],
    "semantic": [{"name": n, **c} for n, c in semantic],
    "not_negotiated": [{"capability": c, "message": m, "result": r} for c, m, r in not_negotiated],
    "raw": [{"name": n, "frame_hex": frame(p)} for n, p in raw_frames],
    "too_long": [{"name": n, "allowed": a, "prefix_hex": struct.pack(">I", a + 1).hex()} for n, a in too_long],
}

# --- limits (§4.5) -----------------------------------------------------------

boundaries = []
highest = {k: high for k, (_, high) in LIMITS.items()}
for name, (low, high) in LIMITS.items():
    optional = name in OPTIONAL_LIMITS
    for label, value, ok in [
        ("zero", 0, False),
        ("below the floor", low - 1, False),
        ("the floor", low, True),
        ("the ceiling", high, True),
        ("above the ceiling", high + 1, False),
        ("null", None, optional),
        ("left out", ..., optional),
        ("text", str(low), False),
    ]:
        boundaries.append({"name": f"{name}: {label}", "limits": change(highest, name, value), "valid": ok})
FILES["limits-v2.json"] = {
    "about": "Limits (§4.5). `boundaries` are whole `limits` objects; an invalid one makes the hello malformed. They are in "
    "a hello without multi_transfer, which is why max_concurrent_transfers may be missing. `effective` gives what two "
    "values make: null is no cap.",
    "table": {
        k: {"floor": low, "ceiling": high, "optional": k in OPTIONAL_LIMITS} for k, (low, high) in LIMITS.items()
    },
    "bao_chunk_log": 4,
    "boundaries": boundaries,
    "effective": [
        {"limit": k, "one": a, "other": b, "effective": e}
        for k, a, b, e in (
            ("max_control_bytes", 4096, 65536, 4096),
            ("max_items_per_page", 10000, 500, 500),
            ("max_file_bytes", None, None, None),
            ("max_file_bytes", None, 1000, 1000),
            ("max_transfer_bytes", 2000, 1000, 1000),
        )
    ],
}

# --- what two hellos make (§4.1, §4.3, §4.4) ----------------------------------

FILES["hello-v2.json"] = {
    "about": "What two hellos make. `capabilities`: those in both lists are `negotiated` (§4.3). An operation that needs one of "
    "`refused` stops before its offer or fetch (§4.4), from either side. `labels`: what a peer `sent` about itself, and what an app "
    "may `show` (§4.1); null is absent.",
    "capabilities": [
        {"name": n, "one": a, "other": b, "negotiated": both, "refused": refused}
        for n, a, b, both, refused in (
            ("two minimal peers", [], [], [], CORE),
            ("two full peers", CORE, CORE, CORE, ["x-preview"]),
            ("a full and a minimal peer", CORE, [], [], CORE),
            (
                "only what both have",
                ["token", "fetch", "pause"],
                ["pause", "token", "delivery"],
                ["pause", "token"],
                ["fetch", "delivery"],
            ),
            (
                "order and repeats mean nothing",
                ["token", "pause", "token"],
                ["pause", "token"],
                ["pause", "token"],
                ["fetch"],
            ),
            ("strings nobody knows", ["later", "token"], ["newer", "token"], ["token"], ["later", "newer"]),
            (
                "names are compared as they are",
                ["token", "Pause"],
                ["TOKEN", "pause", " token"],
                [],
                ["token", "pause"],
            ),
            ("an experiment only one turned on", ["x-preview"], [], [], ["x-preview"]),
            ("a token is never dropped for a peer without it", ["token"], ["fetch"], [], ["token"]),
        )
    ],
    "labels": [
        {
            "name": n,
            "sent": sent,
            "show": {"app": None, "app_version": None, "device_name": None, "device_kind": None} | show,
        }
        for n, sent, show in (
            ("none", {}, {}),
            (
                "all four",
                {k: full[k] for k in ("app", "app_version", "device_name", "device_kind")},
                {"app": "example", "app_version": "1.0", "device_name": "Büro", "device_kind": "cli"},
            ),
            (
                "control characters",
                {"app": "a\nb", "app_version": "1\u001b[2J", "device_name": "\u0000x\u007f\u0085"},
                {"app": "ab", "app_version": "1[2J", "device_name": "x"},
            ),
            ("a kind nobody knows", {"device_kind": "fridge"}, {"device_kind": "other"}),
            ("nothing is left", {"device_name": "\r\n"}, {}),
        )
    ],
}

# --- route policy (§5) -------------------------------------------------------

BOTH, PRIVATE, NONE = ["public", "private"], ["private"], []
POLICIES = {
    "auto": (BOTH, BOTH, "any", BOTH),
    "direct_only": (BOTH, BOTH, "any", NONE),
    "local_only": (NONE, NONE, "lan", NONE),
    "private_only": (PRIVATE, PRIVATE, "any", PRIVATE),
}


def permissions(row):
    return dict(zip(("public_lookup", "signaling_relay", "direct_paths", "payload_relay"), row))


def paths(direct, relays):
    return {
        "lan_direct": True,
        "other_direct": direct == "any",
        "private_relay": "private" in relays,
        "public_relay": "public" in relays,
    }


pairs = []
for one, other in itertools.product(POLICIES, repeat=2):
    a, b = POLICIES[one], POLICIES[other]
    lookup, signal, payload = ([x for x in a[i] if x in b[i]] for i in (0, 1, 3))
    direct = "lan" if "lan" in (a[2], b[2]) else "any"
    pairs.append(
        {
            "one": one,
            "other": other,
            "permissions": permissions((lookup, signal, direct, payload)),
            "control_on": paths(direct, signal),
            "payload_on": paths(direct, payload),
        }
    )
FILES["routes-v2.json"] = {
    "about": "Route policies (§5). `policies` is what each allows, `pairs` the session of every two. `control_on` says whether "
    "the connection may stay on such a path, `payload_on` whether data streams may use it.",
    "policies": {k: permissions(v) for k, v in POLICIES.items()},
    "pairs": pairs,
}

# --- fingerprints (§8.1) -----------------------------------------------------


def fingerprint(peer):
    stream = blake3(b"peerdrop/fingerprint/v2\0" + peer).digest(length=64)
    groups, rejected, at = [], [], 0
    while len(groups) < 3:
        (word,) = struct.unpack_from(">I", stream, 4 * at)
        if word < 4_294_960_000:
            groups.append(f"{word % 10000:04}")
        else:
            rejected.append(at)
        at += 1
    return {
        "peer_id": peer.hex(),
        "stream_hex": stream[: 4 * at].hex(),
        "rejected": rejected,
        "fingerprint": "-".join(groups),
    }


# Real Ed25519 public keys. The last three belong to the secret keys 18514, 46576 and 1702490, as
# 32-byte big-endian numbers: groups that start with zeros, then a rejected third and first word.
PEERS = [
    A,
    B,
    "da8d911d06d8644c470acdd10572bf5d45a569f6bb44541a68c9ae10aae0f4d0",
    "b5ab3cb14c9a3a962dfeac0bd11c9db69791e76830941130f7ef90c977679717",
    "0bd10c43c3a25d6e913fc2297f43cc46c65780677708f0b302fb1c4d2609819d",
]
FILES["fingerprints-v2.json"] = {
    "about": "Peer fingerprints (§8.1). `stream_hex` is the part of the BLAKE3 output that was read and `rejected` the "
    "index of each 4-byte word that was passed over.",
    "cases": [fingerprint(bytes.fromhex(p)) for p in PEERS],
}

# --- manifests (§6.5) --------------------------------------------------------


def pages(entries, size, **wrong):
    chunks = [entries[i : i + size] for i in range(0, len(entries), size)]
    total = sum(e.get("size") or 0 for e in entries)
    digest = blake3(snapshot(entries)).hexdigest()
    first = {
        "manifest": {
            "pages": len(chunks),
            "total_items": len(entries),
            "total_bytes": total,
            "snapshot_blake3": digest,
            **wrong,
        }
    }
    return [
        {
            "type": "offer",
            "transfer_id": ID,
            **({} if i else first),
            "page_index": i,
            "first_item": i * size,
            "items": c,
        }
        for i, c in enumerate(chunks)
    ]


def entry(i, path, **more):
    return {"id": i, "kind": "file", "path": path, "size": 1, **more}


def not_paged(*entries):
    return [{"type": "offer", "transfer_id": ID, "items": list(entries)}]


one, two = entry("1", "a"), entry("2", "b")
pair = [one, two]
gap = pages(pair, 1)
gap[1]["first_item"] = 2
FILES["manifests-v2.json"] = {
    "about": "Paged manifests (§6.5). `valid` gives the hashed bytes and the digest, the same for every page size. `same` "
    "are the items of the first case with fields that are not hashed. Every offer in `invalid`, paged or not, is answered "
    "with decline `manifest_invalid`, before anyone is asked.",
    "valid": [
        {
            "name": n,
            "items": t,
            "hashed_hex": snapshot(t).hex(),
            "snapshot_blake3": blake3(snapshot(t)).hexdigest(),
            "offers": {str(s): pages(t, s) for s in (1, 2, 3)},
        }
        for n, t in (
            ("a file, a directory and an empty file", tree),
            (
                "ids sort as bytes: -, digits, capitals, _, small letters",
                [entry(i, f"p{n}") for n, i in enumerate(["-", "10", "9", "A", "_", "a"])],
            ),
        )
    ],
    "same": [{**tree[0], "blake3": DIGEST, "mime": "text/plain", "seekable": True}, *tree[1:]],
    "invalid": [
        {"name": n, "offers": o}
        for n, o in (
            ("ids out of order", pages([two, one], 1)),
            ("one id twice", pages([one, {**two, "id": "1"}], 1)),
            ("one path twice", pages([one, {**two, "path": "a"}], 1)),
            ("a file in the place of a folder", pages([one, {**two, "path": "a/b"}], 1)),
            ("an unknown length", pages([one, {"id": "2", "kind": "file", "path": "b"}], 1)),
            ("more items than declared", pages(pair, 1, total_items=1)),
            ("fewer items than declared", pages(pair, 1, total_items=3)),
            ("more bytes than declared", pages(pair, 1, total_bytes=1)),
            ("fewer bytes than declared", pages(pair, 1, total_bytes=3)),
            ("fewer pages than declared", pages(pair, 1, pages=3)),
            ("another digest", pages(pair, 1, snapshot_blake3=DIGEST)),
            ("a gap between pages", gap),
            ("one path twice, not paged", not_paged(one, {**two, "path": "a"})),
            ("a file in the place of a folder, not paged", not_paged({**one, "path": "a/b"}, {**two, "path": "a"})),
        )
    ],
}

# --- data streams, mode 0 (§7.1 to §7.3) -------------------------------------


def header(offset, body_len, tid=ID.encode(), iid=b"1", mode=0, flags=0, magic=b"PDD2"):
    return magic + bytes([mode, flags]) + lp(tid) + lp(iid) + struct.pack(">QQ", offset, body_len)


def case(
    name, whole, result, size=..., asked=0, offset=0, body_len=None, trailer=None, body=None, digest=None, more=b""
):
    size = len(whole) if size is ... else size
    body = whole[offset:] if body is None else body
    if body_len is None:
        body_len = UNKNOWN if size is None else len(whole) - offset
    trailer = blake3(whole).digest() if trailer is None else trailer
    return {
        "name": name,
        "offered_size": size,
        "offered_blake3": digest,
        "accepted_offset": asked,
        "whole_hex": whole.hex(),
        "stream_hex": (header(offset, body_len) + body + trailer + more).hex(),
        "result": result,
    }


h = b"hello"
good = header(0, 5)
FILES["data-v2.json"] = {
    "about": "Data streams with mode 0 (§7.1 to §7.3), from the first byte to FIN, for item 1 of `transfer_id`. The receiver "
    "asked for `accepted_offset` and holds that much of `whole_hex`. `layout` takes one header apart: name, offset, bytes. "
    "`bad_headers` are a protocol error: the connection closes with code 1. Streams with mode 1 are in bao-v2.json.",
    "transfer_id": ID,
    "item_id": "1",
    "layout": [
        ["magic", 0, "50444432"],
        ["mode", 4, "00"],
        ["flags", 5, "00"],
        ["tid_len", 6, "0024"],
        ["transfer_id", 8, ID.encode().hex()],
        ["iid_len", 44, "0001"],
        ["item_id", 46, "31"],
        ["offset", 47, "0000000000000000"],
        ["body_len", 55, "0000000000000005"],
    ],
    "header_hex": good.hex(),
    "cases": [
        case("a small file", h, "saved"),
        case("an empty file", b"", "saved"),
        case("the offered digest matches", h, "saved", digest=DIGEST),
        case("the rest of a file: the trailer covers all of it", h, "saved", asked=3, offset=3),
        case("the rest of a file that was complete", h, "saved", asked=5, offset=5),
        case("the sender starts again from 0", h, "saved", asked=3, offset=0),
        case("an unknown length", b"x" * 40, "saved", size=None),
        case("an unknown length, empty", b"", "saved", size=None),
        case("an unknown length, shorter than a trailer", h, "saved", size=None),
        case("a wrong trailer", h, "hash_mismatch", trailer=bytes(32)),
        case("a changed byte", h, "hash_mismatch", body=b"hellp"),
        case("another file than the offered digest", h, "hash_mismatch", digest=blake3(b"other").hexdigest()),
        case("a wrong trailer on an unknown length", h, "hash_mismatch", size=None, trailer=bytes(32)),
        case("an unknown length cut short", b"x" * 40, "hash_mismatch", size=None, trailer=b""),
        case("an unknown length, less than a trailer in all", h, "not_received", size=None, trailer=b""),
        case("the sender stops early", h, "not_received", body=b"he", trailer=b""),
        case("one byte short", h, "not_received", trailer=blake3(h).digest()[:-1]),
        case("one byte after the trailer", h, "not_received", more=b"\0"),
        case("an offset nobody asked for", h, "not_received", offset=3),
        case("another offset than the one asked for", h, "not_received", asked=3, offset=2),
        case("a length that is not the offered one", h, "not_received", body_len=4),
        case("unknown length for a known size", h, "not_received", body_len=UNKNOWN),
        case("a length for an unknown size", h, "not_received", size=None, body_len=5),
    ],
    "bad_headers": [
        {"name": n, "stream_hex": s.hex()}
        for n, s in (
            ("the v1 magic", header(0, 5, magic=b"PDD1")),
            ("mode 2", header(0, 5, mode=2)),
            ("a flag", header(0, 5, flags=1)),
            ("a flag in mode 1", header(0, 5, mode=1, flags=128)),
            ("no transfer id", header(0, 5, tid=b"")),
            ("a transfer id of 65 bytes", header(0, 5, tid=b"x" * 65)),
            ("a transfer id with a space", header(0, 5, tid=b"a b")),
            ("no item id", header(0, 5, iid=b"")),
            ("an item id of 65 bytes", header(0, 5, iid=b"x" * 65)),
            ("an item id that is not ASCII", header(0, 5, iid="ä".encode())),
            ("unknown length from an offset", header(1, UNKNOWN)),
            ("unknown length in mode 1", header(0, UNKNOWN, mode=1)),
            ("mode 1 from inside a chunk group", header(16383, 5, mode=1)),
            ("an offset over 2^53 - 1", header(MAX_INT + 1, 0)),
            ("an end over 2^53 - 1", header(MAX_INT, 1)),
            ("the stream ends inside the header", good[:-1]),
        )
    ],
}

# --- tokens (§8.2, §8.3) -----------------------------------------------------

SECRET = bytes(range(32))
proof = {
    "challenge": CHALLENGE,
    "issuer": A,
    "holder": B,
    "direction": "initiator_to_acceptor",
    "operation": "offer",
    "stream_id": 0,
    "transfer_id": ID,
}


def proof_message(p):
    parts = [bytes.fromhex(p["challenge"])]
    parts += [p[k].encode() for k in ("issuer", "holder", "direction", "operation")]
    parts += [struct.pack(">Q", p["stream_id"]), p["transfer_id"].encode()]
    return b"peerdrop/auth/v2\0" + b"".join(lp(x) for x in parts)


def mac(p):
    return blake3(proof_message(p), key=SECRET).hexdigest()


back = {"direction": "acceptor_to_initiator", "issuer": B, "holder": A, "stream_id": 1}
TOKEN = "pdt_" + base64.urlsafe_b64encode(SECRET).rstrip(b"=").decode()
FILES["tokens-v2.json"] = {
    "about": "Token proofs (§8.2, §8.3). Each of `wrong` shows what the issuer reads, and the mac that was made for "
    "`proofs[0]`: the answer is decline `token_invalid`.",
    "token": TOKEN,
    "secret_hex": SECRET.hex(),
    "token_id": blake3(b"peerdrop/token-id/v2\0" + SECRET).hexdigest()[:16],
    "proofs": [
        {**p, "message_hex": proof_message(p).hex(), "mac": mac(p)}
        for p in (
            proof,
            {**proof, "operation": "fetch"},
            {**proof, "stream_id": 4},
            {**proof, "transfer_id": "t-2"},
            {**proof, **back},
            {**proof, **back, "operation": "fetch", "stream_id": 5},
            # A link's secret, proven in `x-pair` (§11.3).
            {**proof, "operation": "x-pair", "transfer_id": ""},
        )
    ],
    "wrong": [
        {"name": n, **proof, **c, "mac": mac(proof)}
        for n, c in (
            ("a proof from another session", {"challenge": "ff" * 32}),
            ("a proof from another stream", {"stream_id": 4}),
            ("a proof for another transfer", {"transfer_id": "t-2"}),
            ("a proof for the other operation", {"operation": "fetch"}),
            ("a proof sent the other way", {"direction": "acceptor_to_initiator"}),
            ("a proof of another holder", {"holder": A}),
            ("a proof for another issuer", {"issuer": B}),
        )
    ],
    "not_tokens": [
        "",
        "pdt_",
        "pdt_AAECAw",
        "PDT_" + "A" * 43,
        *("pdt_" + "A" * 42 + x for x in ("AA", "B", "=", "+")),
    ],
}

# --- links (§10.1) and paths (§6.3) ------------------------------------------

P = "peerdrop://v2/"


def link(text, **read):
    return {"link": text, "peer": A, "mode": "push", "relays": [], "addrs": [], "hosts": [], "token": None, **read}


R1, R2 = "https://relay.example/", "https://relay2.example./a%20b"
RELAY_1, RELAY_2 = "&r=https://relay.example/", "&r=https://relay2.example./a%2520b"
V6 = "&a=%5B2001:db8:1111:2222:3333:4444:5555:6666%5D:40000"
MANY = ["10.0.0.5:4000", "172.17.0.1:4000", "192.168.1.5:4000", "198.51.100.7:4000", "203.0.113.9:4000"]


def a(*addrs):
    return "".join("&a=" + x for x in addrs)


# One address of each kind, a relay and a name, and what each policy leaves of them.
# Loopback, as no other address is on the local network of every device (§9.1).
EVERY_HINT = (
    P + A + "?m=push" + RELAY_1 + a("127.0.0.1:4000", "198.51.100.7:4000", "100.64.0.1:4000") + "&h=nas.example:4000"
)


def kept(policy, relays, addrs, hosts):
    return {"policy": policy, "relays": relays, "addrs": addrs, "hosts": hosts}


FILES["links-v2.json"] = {
    "about": "Links (§10.1). A reader refuses every link in `invalid`. `qr`: `link` is the full link as it is written, and `qr` the "
    "short one for a QR code, or null if there is none and people get the full link as text or a file. `routes`: the hints "
    "of `link` that a peer may use, by its own policy and without any private relay on its list; a name that is left out is "
    "never looked up. `wrapped`: the same link behind a web page.",
    "valid": [
        link(P + A),
        link(P + A + "?m=pull#" + TOKEN, mode="pull", token=TOKEN),
        link(
            P + A + "?a=192.0.2.7:4000&a=%5B2001%3Adb8%3A%3A1%5D%3A4000", addrs=["192.0.2.7:4000", "[2001:db8::1]:4000"]
        ),
        link(
            P + A + "?r=https%3A%2F%2Frelay.example%2F&h=nas.local:4000",
            relays=["https://relay.example/"],
            hosts=["nas.local:4000"],
        ),
        link(P + A + "?later=1&later=2"),
        link(P + A + "?later&&m=pull&", mode="pull"),
        link(P + A + "?m=%70ull&r=https%3a%2f%2Frelay.example/a+b", mode="pull", relays=["https://relay.example/a+b"]),
        link(P + A + "?m=push" + RELAY_1 + RELAY_2, relays=[R1, R2]),
        link(
            P + A + "?h=xn--bcher-kva.example:1&h=NAS-1.local:65535",
            hosts=["xn--bcher-kva.example:1", "NAS-1.local:65535"],
        ),
        link(P + A + "?a=[2001:DB8:0::1]:4000", addrs=["[2001:db8::1]:4000"]),
    ],
    "invalid": [
        {"name": n, "link": x}
        for n, x in (
            ("another scheme", "https://v2/" + A),
            ("version 1", "peerdrop://v1/" + A),
            ("no peer", P),
            ("a short peer", P + A[:-2]),
            ("uppercase peer", P + A.upper()),
            ("an unknown mode", P + A + "?m=both"),
            ("two modes", P + A + "?m=push&m=push"),
            ("a broken token", P + A + "#pdt_x"),
            ("an address without a port", P + A + "?a=192.0.2.7"),
            ("a name in the place of an address", P + A + "?a=nas.local:4000"),
            ("a host without a port", P + A + "?h=nas.local"),
            ("port 0", P + A + "?a=192.0.2.7:0"),
            ("a broken escape", P + A + "?r=%2"),
            ("a relay that is not https", P + A + "?r=http%3A%2F%2Frelay.example%2F"),
            ("no version", "peerdrop://" + A),
            ("version 3", "peerdrop://v3/" + A),
            ("version 20", "peerdrop://v20/" + A),
            ("two modes that disagree", P + A + "?m=push&m=pull"),
            ("a mode without a value", P + A + "?m"),
            ("a name with an escape, which some readers take for a second mode", P + A + "?m=push&%6D=pull"),
            ("an escape that is not hex", P + A + "?later=%zz"),
            ("an escape with a sign", P + A + "?later=%+1"),
            ("a value that is not UTF-8", P + A + "?later=%FF"),
            ("an empty token", P + A + "#"),
            ("port 65536", P + A + "?a=192.0.2.7:65536"),
            ("a port with a sign", P + A + "?a=192.0.2.7:+80"),
            ("a port with a leading zero", P + A + "?a=192.0.2.7:080"),
            ("an IPv6 address without brackets", P + A + "?a=2001:db8::1:4000"),
            ("an IPv6 address with a zone", P + A + "?a=%5Bfe80::1%253%5D:4000"),
            ("a relay without a host", P + A + "?r=https://"),
            ("a relay with a user name", P + A + "?r=https://relay.example%40192.0.2.7/"),
            ("a relay with a line break", P + A + "?r=https://relay.example/%0A"),
            ("a host with port 0", P + A + "?h=nas.local:0"),
            ("a host with port 65536", P + A + "?h=nas.local:65536"),
            ("no host", P + A + "?h=:4000"),
            ("an address in the place of a host", P + A + "?h=192.0.2.7:4000"),
            ("an IPv6 address in the place of a host", P + A + "?h=%5B2001:db8::1%5D:4000"),
            ("a number that some systems read as an address", P + A + "?h=0x7f000001:4000"),
            ("a host with a space", P + A + "?h=nas%20one.local:4000"),
            ("a host with a zero byte", P + A + "?h=nas.local%00.example:4000"),
            ("a host that is a path", P + A + "?h=nas.local/a:4000"),
            ("a host that is not in ASCII", P + A + "?h=b%C3%BCcher.example:4000"),
            ("a host with an empty label", P + A + "?h=nas..local:4000"),
            ("a label that starts with a hyphen", P + A + "?h=-nas.local:4000"),
            ("a label of 64 characters", P + A + "?h=" + "x" * 64 + ".local:4000"),
            ("a host of 254 characters", P + A + "?h=" + ("x" * 49 + ".") * 5 + "com2:4000"),
        )
    ],
    "qr": [
        {"name": n, "link": full, "qr": short}
        for n, full, short in (
            ("no hints", P + A + "?m=push#" + TOKEN, P + A + "?m=push#" + TOKEN),
            (
                "many addresses: one public and one private, and not that of a container",
                P + A + "?m=push" + RELAY_1 + RELAY_2 + a(*MANY) + "#" + TOKEN,
                P + A + "?m=push" + RELAY_1 + a("198.51.100.7:4000", "10.0.0.5:4000") + "#" + TOKEN,
            ),
            (
                "a name before an address",
                P + A + "?m=pull" + a(*MANY) + "&h=nas.example:4000",
                P + A + "?m=pull" + a("10.0.0.5:4000") + "&h=nas.example:4000",
            ),
            (
                "only private addresses",
                P + A + "?m=push" + a("127.0.0.1:1", "172.17.0.1:1", "192.168.1.5:1", "192.168.2.5:1"),
                P + A + "?m=push" + a("192.168.1.5:1", "192.168.2.5:1"),
            ),
            (
                "a container, a VPN and the same computer come last",
                P + A + "?m=push" + a("100.64.0.1:1", "127.0.0.1:1", "172.17.0.1:1"),
                P + A + "?m=push" + a("100.64.0.1:1", "172.17.0.1:1"),
            ),
            (
                "an address and a relay that do not fit together",
                P + A + "?m=push&r=https://" + "r" * 63 + ".example/" + V6 + "#" + TOKEN,
                None,
            ),
            (
                "a second address that does not fit, and one that does",
                P
                + A
                + "?m=push&r=https://"
                + "r" * 40
                + ".example/"
                + a("192.0.2.7:1")
                + V6
                + V6.replace("6666", "7777")
                + a("%5Bfe80::1%5D:1")
                + "#"
                + TOKEN,
                P
                + A
                + "?m=push&r=https://"
                + "r" * 40
                + ".example/"
                + a("192.0.2.7:1")
                + a("%5Bfe80::1%5D:1")
                + "#"
                + TOKEN,
            ),
            ("a relay that does not fit", P + A + "?m=push&r=https://relay.example/" + "x" * 160 + a(*MANY), None),
            ("a name that does not fit", P + A + "?m=push&h=" + ("x" * 49 + ".") * 4 + "example:4000", None),
        )
    ],
    "routes": [
        {"link": EVERY_HINT, **kept(*row)}
        for row in (
            ("auto", [R1], ["127.0.0.1:4000", "198.51.100.7:4000", "100.64.0.1:4000"], ["nas.example:4000"]),
            ("direct_only", [R1], ["127.0.0.1:4000", "198.51.100.7:4000", "100.64.0.1:4000"], ["nas.example:4000"]),
            ("local_only", [], ["127.0.0.1:4000"], []),
            ("private_only", [], ["127.0.0.1:4000", "198.51.100.7:4000", "100.64.0.1:4000"], []),
        )
    ],
    "wrapped": [
        {"link": x, "page": "https://example.app/receive#" + quote(x, safe="")}
        for x in (P + A, P + A + "?m=push" + RELAY_2 + V6 + "&h=nas.example:4000#" + TOKEN)
    ],
}
ROOT = "C:\\Users\\alex\\Downloads"
LONGEST = "/".join(["x" * 127] * 8) + "y"
FILES["paths-v2.json"] = {
    "about": "Item paths (§6.3). A receiver never writes to a path in `refused`. `same_place` pairs may not end as one file: "
    "the receiver saves the second under another name or leaves it out, whichever comes first. `file_and_folder` is the same "
    "for a file and a folder of another file. `contradictions` are the sender's mistake, and `no_contradictions` are not. "
    "`roots` are files (with a dot) and folders that a person chose, and the names the offer gives them. `not_unicode_hex` "
    "are POSIX names that a sender reports and does not offer. `windows_too_long` are paths below `root` that a Windows "
    "receiver saves under a shorter name or leaves out, and `windows_fits` those that it takes as they are.",
    "fine": ["a", "a/b.txt", "ä/日本.txt", ".hidden", "a b", "a..b", "...", "x" * 200, LONGEST],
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
        "a/..",
        ".",
        "a/./b",
        "a//b",
        "a/",
        "a\0b",
        "a\nb",
        "a\x7fb",
        "a\n",
        LONGEST + "y",
        "ä" * 513,
    ],
    "refused_on_windows": [
        "CON",
        "con.txt",
        "a/NUL",
        "COM1",
        "LPT9.log",
        "a.txt:x",
        "a.",
        "a ",
        "a/b./c",
        "a<b",
        "a|b",
        "a?b",
        "a*b",
        'a"b',
    ],
    "same_place": [
        ["a.txt", "A.TXT"],
        ["\u00e9.txt", "e\u0301.txt"],
        ["\u00c9.txt", "e\u0301.txt"],
        ["\u03c3.txt", "\u03c2.txt"],
        ["a/b.txt", "A/B.txt"],
    ],
    "file_and_folder": [["a", "A/b.txt"], ["\u00e9", "e\u0301/b.txt"]],
    "contradictions": [
        [["file", "a"], ["file", "a"]],
        [["file", "a"], ["file", "a/b"]],
        [["file", "x/a/b"], ["file", "x/a"]],
        [["dir", "x/a/b"], ["file", "x/a"]],
    ],
    "no_contradictions": [
        [["dir", "a"], ["file", "a/b"]],
        [["file", "a"], ["file", "A"]],
        [["file", "a"], ["file", "A/b"]],
        [["file", "a"], ["file", "ab/c"]],
    ],
    "roots": [
        {"chosen": ["1/photos", "2/photos"], "offered": ["photos", "photos (2)"]},
        {"chosen": ["2/photos", "1/photos"], "offered": ["photos (2)", "photos"]},
        {"chosen": ["1/a.txt", "2/a.txt", "3/a (2).txt"], "offered": ["a.txt", "a (3).txt", "a (2).txt"]},
        {"chosen": ["1/photos", "1/photos"], "offered": ["photos"]},
    ],
    "not_unicode_hex": ["66ff6f", "ff", "c3", "eda080"],
    "windows_fits": [
        {"root": ROOT, "path": "d" * 100 + "/" + "f" * 80 + ".txt"},
        {"root": ROOT, "path": "\u00e4" * 100 + "/" + "\u65e5" * 60 + ".txt"},
    ],
    "windows_too_long": [
        {"root": ROOT, "path": "d" * 100 + "/" + "f" * 150 + ".txt"},
        {"root": ROOT, "path": "d" * 120 + "/" + "e" * 120 + "/f.txt"},
        {"root": ROOT, "path": "/".join(["\U0001f4f7" * 30] * 4) + "/f.txt"},
    ],
}


# --- meeting by code (Â§11.2) -------------------------------------------------

# Published: RFC 9382 appendix B, P256-SHA256-HKDF-HMAC without AAD. It proves TT, the key schedule
# and the MACs, which do not depend on the curve. A, B, w, pA, pB, K, Ke, Ka, KcA, KcB, A conf, B conf.
RFC9382 = [
    (
        "server",
        "client",
        "2ee57912099d31560b3a44b1184b9b4866e904c49d12ac5042c97dca461b1a5f",
        "04a56fa807caaa53a4d28dbb9853b9815c61a411118a6fe516a8798434751470f9010153ac33d0d5f2047ffdb1a3e42c9b4e6be662766e1eeb4116988ede5f912c",
        "0406557e482bd03097ad0cbaa5df82115460d951e3451962f1eaf4367a420676d09857ccbc522686c83d1852abfa8ed6e4a1155cf8f1543ceca528afb591a1e0b7",
        "0412af7e89717850671913e6b469ace67bd90a4df8ce45c2af19010175e37eed69f75897996d539356e2fa6a406d528501f907e04d97515fbe83db277b715d3325",
        "0e0672dc86f8e45565d338b0540abe69",
        "15bdf72e2b35b5c9e5663168e960a91b",
        "00c12546835755c86d8c0db7851ae86f",
        "a9fa3406c3b781b93d804485430ca27a",
        "58ad4aa88e0b60d5061eb6b5dd93e80d9c4f00d127c65b3b35b1b5281fee38f0",
        "d3e2e547f1ae04f2dbdbf0fc4b79f8ecff2dff314b5d32fe9fcef2fb26dc459b",
    ),
    (
        "",
        "client",
        "0548d8729f730589e579b0475a582c1608138ddf7054b73b5381c7e883e2efae",
        "04a897b769e681c62ac1c2357319a3d363f610839c4477720d24cbe32f5fd85f44fb92ba966578c1b712be6962498834078262caa5b441ecfa9d4a9485720e918a",
        "04e0f816fd1c35e22065d5556215c097e799390d16661c386e0ecc84593974a61b881a8c82327687d0501862970c64565560cb5671f696048050ca66ca5f8cc7fc",
        "048f83ec9f6e4f87cc6f9dc740bdc2769725f923364f01c84148c049a39a735ebda82eac03e00112fd6a5710682767cff5361f7e819e53d8d3c3a2922e0d837aa6",
        "642f05c473c2cd79909f9a841e2f30a7",
        "0bf89b18180af97353ba198789c2b963",
        "c6be376fc7cd1301fd0a13adf3e7bffd",
        "b7243f4ae60440a49b3f8cab3c1fba07",
        "47d29e6666af1b7dd450d571233085d7a9866e4d49d2645e2df975489521232b",
        "3313c5cefc361d27fb16847a91c2a73b766ffa90a4839122a9b70a2f6bd1d6df",
    ),
    (
        "server",
        "",
        "626e0cdc7b14c9db3e52a0b1b3a768c98e37852d5db30febe0497b14eae8c254",
        "04f88fb71c99bfffaea370966b7eb99cd4be0ff1a7d335caac4211c4afd855e2e15a873b298503ad8ba1d9cbb9a392d2ba309b48bfd7879aefd0f2cea6009763b0",
        "040c269d6be017dccb15182ac6bfcd9e2a14de019dd587eaf4bdfd353f031101e7cca177f8eb362a6e83e7d5e729c0732e1b528879c086f39ba0f31a9661bd34db",
        "0445ee233b8ecb51ebd6e7da3f307e88a1616bae2166121221fdc0dadb986afaf3ec8a988dc9c626fa3b99f58a7ca7c9b844bb3e8dd9554aafc5b53813504c1cbe",
        "005184ff460da2ce59062c87733c299c",
        "3521297d736598fc0a1127600efa1afb",
        "f3da53604f0aeecea5a33be7bddf6edf",
        "9e3f86848736f159bd92b6e107ec6799",
        "bc9f9bbe99f26d0b2260e6456e05a86196a3307ec6663a18bf6ac825736533b2",
        "c2370e1bf813b086dff0d834e74425a06e6390f48f5411900276dcccc5a297ec",
    ),
    (
        "",
        "",
        "7bf46c454b4c1b25799527d896508afd5fc62ef4ec59db1efb49113063d70cca",
        "04a65b367a3f613cf9f0654b1b28a1e3a8a40387956c8ba6063e8658563890f46ca1ef6a676598889fc28de2950ab8120b79a5ef1ea4c9f44bc98f585634b46d66",
        "04589f13218822710d98d8b2123a079041052d9941b9cf88c6617ddb2fcc0494662eea8ba6b64692dc318250030c6af045cb738bc81ba35b043c3dcb46adf6f58d",
        "041a3c03d51b452537ca2a1fea6110353c6d5ed483c4f0f86f4492ca3f378d40a994b4477f93c64d928edbbcd3e85a7c709b7ea73ee97986ce3d1438e135543772",
        "fc6374762ba5cf11f4b2caa08b2cd1b9",
        "907ae0e26e8d6234318d91583cd74c86",
        "5dbd2f477166b7fb6d61febbd77a5563",
        "7689b4654407a5faeffdc8f18359d8a3",
        "dfb4db8d48ae5a675963ea5e6c19d98d4ea028d8e898dad96ea19a80ade95dca",
        "d0f0609d1613138d354f7e95f19fb556bf52d751947241e8c7118df5ef0ae175",
    ),
]

# Published: RFC 9588 appendix, the edwards25519 group. It proves the points. Scalars are
# little-endian: w, x, y, X, Y, T, S, K. Its x and y hold the cofactor, so its K is x(S - wN).
RFC9588 = [
    (
        "des3-cbc-sha1",
        "a1f1a25cbd8e3092667e2fddba8ecd24f2c9cef124f7a3371ae81e11cad42a07",
        "201012d07bfd48ddfa33c4aac4fb1e229fb0d043cfe65ebfb14399091c71a723",
        "500b294797b8b042aca1bedc0f5931a4f52c537b3608b2d05cc8a2372f439f25",
        "ec274df1920dc0f690c8741b794127233745444161016ef950ad75c51db58c3e",
        "d90974f1c42dac1cd4454561ac2d49af762f2ac87bf02436d461e7b661b43028",
        "18f511e750c97b592acd30db7d9e5fca660389102e6bf610c1bfbed4616c8362",
        "5d10705e0d1e43d5dbf30240ccfbde4a0230c70d4c79147ab0b317edad2f8ae7",
        "25bde0d875f0feb5755f45ba5e857889d916ecf7476f116aa31dc3e037ec4292",
    ),
    (
        "rc4-hmac",
        "2713c1583c53861520b849bfef0525cd4fe82215b3ea6fcd896561d48048f40c",
        "c8a62e7b626f44cad807b2d695450697e020d230a738c5cd5691cc781dce8754",
        "18fe7c1512708c7fd06db270361f04593775bc634ceaf45347e5c11c38aae017",
        "b0bcbbdd25aa031f4608d0442dd4924be7731d49c089a8301859d77343ffb567",
        "7d1ab8aeda1a2b1f9eab8d11c0fda60b616005d0f37d1224c5f12b8649f579a5",
        "7db465f1c08c64983a19f560bce966fe5306c4b447f70a5bca14612a92da1d63",
        "38f8d4568090148ebc9fd17c241b4cc2769505a7ca6f3f7104417b72b5b5cf54",
        "03e75edd2cd7e7677642dd68736e91700953ac55dc650e3c2a1b3b4acdb800f8",
    ),
    (
        "aes128-cts-hmac-sha1-96",
        "17c2a9030afb7c37839bd4ae7fdfeb179e99e710e464e62f1fb7c9b67936f30b",
        "50be049a5a570fa1459fb9f666e6fd80602e4e87790a0e567f12438a2c96c138",
        "b877afe8612b406d96be85bd9f19d423e95be96c0e1e0b5824127195c3ed5917",
        "e73a443c678913eb4a0cad5cbd3086cf82f65a5a91b611e01e949f5c52efd6dd",
        "473c5b44ed2be9cb50afe1762b535b3930530489816ea6bd962622cccf39f6e8",
        "9e9311d985c1355e022d7c3c694ad8d6f7ad6d647b68a90b0fe46992818002da",
        "fbe08f7f96cd5d4139e7c9eccb95e79b8ace41e270a60198c007df18525b628e",
        "c2f7f99997c585e6b686ceb62db42f17cc70932def3bb4cf009e36f22ea5473d",
    ),
    (
        "aes256-cts-hmac-sha1-96",
        "35b35ca126156b5bf4ec8b90e9545060f2108f1b6aa97b381012b9400c9e3f0e",
        "88c6c0a4f0241ef217c9788f02c32d00b72e4310748cd8fb5f94717607e6417d",
        "88b859df58ef5c69bacdfe681c582754eaab09a74dc29cff50b328613c232f55",
        "23c48eaff2721051946313840723b38f563c59b92043d6ffd752f95781af0327",
        "3d51486ec1d9be69bc45386bb675c013db87fd0488f6a9cacf6b43e8c81a0641",
        "6f301aacae1220e91be42868c163c5009aeea1e9d9e28afcfc339cda5e7105b5",
        "9e2cc32908fc46273279ec75354b4aeafa70c3d99a4d507175ed70d80b255dda",
        "cf57f58f6e60169d2ecc8f20bb923a8e4c16e5bc95b9e64b5dc870da7026321b",
    ),
]

# Ed25519 in affine coordinates: slow and not constant-time, so for vectors only.
P25519, L25519 = 2**255 - 19, 2**252 + 27742317777372353535851937790883648493
D25519 = -121665 * pow(121666, -1, P25519) % P25519


def ed_add(p, q):
    (x1, y1), (x2, y2) = p, q
    t = D25519 * x1 * x2 * y1 * y2 % P25519
    return (
        (x1 * y2 + x2 * y1) * pow(1 + t, -1, P25519) % P25519,
        (y1 * y2 + x1 * x2) * pow(1 - t, -1, P25519) % P25519,
    )


def ed_mul(k, p):
    out = (0, 1)
    while k:
        if k & 1:
            out = ed_add(out, p)
        p, k = ed_add(p, p), k >> 1
    return out


def ed_neg(p):
    return -p[0] % P25519, p[1]


def ed_encode(p):
    return (p[1] | (p[0] & 1) << 255).to_bytes(32, "little")


def ed_decode(data):
    """None if no point has this y."""
    number = int.from_bytes(data, "little")
    y, sign = number & (2**255 - 1), number >> 255
    square = (y * y - 1) * pow(D25519 * y * y + 1, -1, P25519) % P25519
    x = pow(square, (P25519 + 3) // 8, P25519)
    if (x * x - square) % P25519:
        x = x * pow(2, (P25519 - 1) // 4, P25519) % P25519
    if (x * x - square) % P25519:
        return None
    return (x if x & 1 == sign else -x % P25519), y % P25519


G = ed_decode((4 * pow(5, -1, P25519) % P25519).to_bytes(32, "little"))
M = ed_decode(bytes.fromhex("d048032c6ea0b6d697ddc2e86bda85a33adac920f1bf18e1b0c6d166a5cecdaf"))
N = ed_decode(bytes.fromhex("d3bfb518f44f3430f29d0c92af503865a1ed3281dc69b35dd868ba85f886c4ab"))
AAD = b"peerdrop/pake/v2"


def hmac256(key, data):
    return hmac.digest(key, data, "sha256")


def key_schedule(a, b, share_a, share_b, k, w, aad):
    """RFC 9382, sections 3.3 and 4. `w` is big-endian."""
    tt = b"".join(struct.pack("<Q", len(x)) + x for x in (a, b, share_a, share_b, k, w))
    digest = hashlib.sha256(tt).digest()
    ke, ka = digest[:16], digest[16:]
    # HKDF without salt, for one block of output.
    confirmation = hmac256(hmac256(bytes(32), ka), b"ConfirmationKeys" + aad + b"\x01")
    kca, kcb = confirmation[:16], confirmation[16:]
    return {
        "tt": tt.hex(), "ke": ke.hex(), "ka": ka.hex(), "kca": kca.hex(), "kcb": kcb.hex(),
        "confirm_a": hmac256(kca, tt).hex(), "confirm_b": hmac256(kcb, tt).hex(),
    }  # fmt: skip


published_schedules = []
for id_a, id_b, w, share_a, share_b, k, *rest in RFC9382:
    case_ = key_schedule(id_a.encode(), id_b.encode(), *map(bytes.fromhex, (share_a, share_b, k, w)), b"")
    assert [case_[n] for n in ("ke", "ka", "kca", "kcb", "confirm_a", "confirm_b")] == rest
    published_schedules.append({"a": id_a, "b": id_b, "w": w, "share_a": share_a, "share_b": share_b, "k": k, **case_})

published_groups = []
for name, w, x, y, X, Y, share_a, share_b, k in RFC9588:
    nw, nx, ny = (int.from_bytes(bytes.fromhex(v), "little") for v in (w, x, y))
    assert ed_encode(ed_mul(nx, G)).hex() == X and ed_encode(ed_mul(ny, G)).hex() == Y
    assert ed_encode(ed_add(ed_mul(nx, G), ed_mul(nw, M))).hex() == share_a
    assert ed_encode(ed_add(ed_mul(ny, G), ed_mul(nw, N))).hex() == share_b
    from_b = ed_add(ed_decode(bytes.fromhex(share_b)), ed_neg(ed_mul(nw, N)))
    assert ed_encode(ed_mul(nx, from_b)).hex() == k
    # RFC 9382 multiplies by the cofactor once more.
    k_9382 = ed_encode(ed_mul(8 * nx, from_b)).hex()
    published_groups.append(
        {"name": name, "w": w, "x": x, "y": y, "share_a": share_a, "share_b": share_b, "k_9588": k, "k": k_9382}
    )


def number_of(ke, one, other):
    """The number people compare, and how many words were passed over."""
    small, large = sorted((one, other))
    hasher = blake3(b"peerdrop/sas/v2\0" + lp(ke) + lp(small.encode()) + lp(large.encode()))
    passed = 0
    while True:
        word = int.from_bytes(hasher.digest(length=4, seek=4 * passed), "big")
        if word < 4_294_000_000:
            number = f"{word % 1_000_000:06}"
            return f"{number[:3]}-{number[3:]}", passed
        passed += 1


def password(extension, code):
    """`w`, as a number."""
    salt = b"peerdrop/pake/v2\0" + extension.encode()
    long = hashlib.scrypt(code.encode(), salt=salt, n=32768, r=8, p=1, maxmem=2**26, dklen=64)
    return int.from_bytes(long, "little") % L25519


def meeting(name, extension, code, a, b, seed):
    w = password(extension, code)
    x, y = (int.from_bytes(hashlib.sha512(f"{seed} {n}".encode()).digest(), "little") % L25519 for n in "xy")
    share_a, share_b = ed_add(ed_mul(x, G), ed_mul(w, M)), ed_add(ed_mul(y, G), ed_mul(w, N))
    k = ed_mul(8 * x, ed_add(share_b, ed_neg(ed_mul(w, N))))
    assert k == ed_mul(8 * y, ed_add(share_a, ed_neg(ed_mul(w, M)))) and k != (0, 1)
    keys = key_schedule(
        a.encode(), b.encode(), ed_encode(share_a), ed_encode(share_b), ed_encode(k), w.to_bytes(32, "big"), AAD
    )
    return {
        "name": name, "extension": extension, "code": code, "initiator": a, "acceptor": b,
        "w_big_endian": w.to_bytes(32, "big").hex(),
        "x_little_endian": x.to_bytes(32, "little").hex(), "y_little_endian": y.to_bytes(32, "little").hex(),
        "share_a": ed_encode(share_a).hex(), "share_b": ed_encode(share_b).hex(), "k": ed_encode(k).hex(),
        **keys, "number": number_of(bytes.fromhex(keys["ke"]), a, b)[0],
    }  # fmt: skip


meetings = [
    meeting("the initiator's id is the larger one", "x-short-code", "417-abandon-zebra-useful", B, A, 1),
    meeting("the same code, the other way round", "x-short-code", "417-abandon-zebra-useful", A, B, 2),
    meeting("another code", "x-short-code", "7-ability-able-about", A, B, 3),
    meeting("the code of a meeting does not fit a pairing", "x-pake-pair", "417-abandon-zebra-useful", B, A, 1),
]
passes_over = next(ke for n in itertools.count() if number_of(ke := hashlib.sha256(b"%d" % n).digest()[:16], A, B)[1])
zeros_in_front = next(
    ke for n in itertools.count() if number_of(ke := hashlib.sha256(b"%d" % n).digest()[:16], A, B)[0].startswith("00")
)

w_ = password("x-short-code", "417-abandon-zebra-useful")
order_8 = next(
    t
    for y in itertools.count(2)
    if (p := ed_decode(y.to_bytes(32, "little"))) and ed_mul(4, t := ed_mul(L25519, p)) != (0, 1)
)
small = [
    ("the identity", (0, 1)),
    ("a point of order 2", ed_mul(4, order_8)),
    ("a point of order 4", ed_mul(2, order_8)),
    ("a point of order 8", order_8),
]
no_point = next(y for y in itertools.count(2) if ed_decode(y.to_bytes(32, "little")) is None)
bad_shares = [{"name": name, "share": ed_encode(p).hex()} for name, p in small]
bad_shares += [
    {"name": "a good point with a point of order 8 added", "share": ed_encode(ed_add(G, order_8)).hex()},
    {"name": "no point of the curve", "share": no_point.to_bytes(32, "little").hex()},
    {"name": "y is p + 1, so the identity in another spelling", "share": (P25519 + 1).to_bytes(32, "little").hex()},
    {"name": "x is 0 with the sign bit set", "share": (1 | 1 << 255).to_bytes(32, "little").hex()},
    {"name": "all ones", "share": "ff" * 32},
]

WORDS = (HERE / "code-words-v2.txt").read_text("utf-8").split()
assert len(WORDS) == len(set(WORDS)) == 2048 and WORDS == sorted(WORDS)
mac_, share_ = meetings[0]["confirm_a"], meetings[0]["share_a"]
share_message, confirm_message = (
    {"type": "x-pake-share", "slot": 417, "share": share_},
    {"type": "x-pake-confirm", "mac": mac_},
)

FILES["spake2-v2.json"] = {
    "about": "Meeting by code (Â§11.2), which is experimental, off unless a person turns it on, and has had no outside review of its cryptography. `rfc9382` and `rfc9588` hold published numbers. Everything else here is SELF-GENERATED: no one has published vectors for this suite on this curve. It was made by generate_v2.py, which shares no code with the Rust or the Python peer, and both peers check it.",
    "rfc9382": {
        "source": "Published: RFC 9382 appendix B. The suite is P-256 and there is no AAD, so it proves the transcript, the key schedule and the MACs, and no points.",
        "cases": published_schedules,
    },
    "rfc9588": {
        "source": "Published: RFC 9588 appendix, edwards25519. Scalars are little-endian. Its `k_9588` has no cofactor; `k` is 8 times it, as RFC 9382 asks, and is self-generated.",
        "cases": published_groups,
    },
    "meetings": {"source": "Self-generated", "aad": AAD.decode(), "cases": meetings},
    "numbers": {
        "source": "Self-generated",
        "cases": [
            {
                "name": name,
                "ke": ke.hex(),
                "one": A,
                "other": B,
                "number": number_of(ke, A, B)[0],
                "passed_over": number_of(ke, A, B)[1],
            }
            for name, ke in [("a word is passed over", passes_over), ("zeros in front", zeros_in_front)]
        ],
    },
    "bad_shares": {"source": "Self-generated", "cases": bad_shares},
    "cancels": {
        "source": "Self-generated",
        "about": "A good point that makes K the identity: the other side sent w times its own constant.",
        "code": "417-abandon-zebra-useful",
        "extension": "x-short-code",
        "from_initiator": ed_encode(ed_mul(w_, M)).hex(),
        "from_acceptor": ed_encode(ed_mul(w_, N)).hex(),
    },
    "codes": {
        "source": "Self-generated",
        "words_blake3": blake3("\n".join(WORDS).encode()).hexdigest(),
        "good": [
            {"typed": typed, "slot": slot, "code": code}
            for typed, slot, code in [
                ("417-abandon-zebra-useful", 417, "417-abandon-zebra-useful"),
                ("  417 Abandon  ZEBRA\tuseful\n", 417, "417-abandon-zebra-useful"),
                ("1 - able -- able-able", 1, "1-able-able-able"),
                ("999-zoo-zoo-zoo", 999, "999-zoo-zoo-zoo"),
            ]
        ],
        "bad": [
            "",
            "417",
            "417-abandon-zebra",
            "417-abandon-zebra-useful-zoo",
            "abandon-zebra-useful-417",
            "0-abandon-zebra-useful",
            "1000-abandon-zebra-useful",
            "0417-abandon-zebra-useful",
            "+7-abandon-zebra-useful",
            "417-abandon-zebra-peerdrop",
            "417-abandon-zebra-us\u00e9ful",
            "\u0664\u0661\u0667-abandon-zebra-useful",
            "417_abandon_zebra_useful",
            "417\u00a0abandon\u00a0zebra\u00a0useful",
        ],
    },  # fmt: skip
    "messages": {
        "source": "Self-generated",
        "valid": [
            {"name": "the initiator's share", "message": share_message},
            {"name": "the acceptor's share", "message": change(share_message, "slot", ...)},
            {"name": "a null slot", "message": change(share_message, "slot", None)},
            {"name": "a confirmation", "message": confirm_message},
        ],
        "malformed": [
            {"name": "a share without a share", "message": change(share_message, "share", ...)},
            {"name": "a share that is too short", "message": change(share_message, "share", share_[:-2])},
            {"name": "a share in capitals", "message": change(share_message, "share", "AB" * 32)},
            {"name": "slot 0", "message": change(share_message, "slot", 0)},
            {"name": "slot 1000", "message": change(share_message, "slot", 1000)},
            {"name": "a slot as text", "message": change(share_message, "slot", "417")},
            {"name": "a confirmation without a MAC", "message": change(confirm_message, "mac", ...)},
            {"name": "a MAC that is too long", "message": change(confirm_message, "mac", mac_ + "00")},
        ],
    },
}


# --- pairing (§11.3) ----------------------------------------------------------

# Devices that run the implementation under test, and what their people do. conformance.md explains
# the steps.


def pairs(who, with_, by="code", ends="paired", says=None, label=None, warned=()):
    step = {"do": "pair", "who": who, "with": with_, "by": by, "ends": ends}
    step |= {"says": says} if says else {}
    step |= {"label": label} if label else {}
    return step | ({"warned": list(warned)} if warned else {})


def probes(who, of, hears):
    return {"do": "probe", "who": who, "of": of, "hears": hears}


def offers(who, to, ends, asked=True, says="yes", **more):
    return {"do": "offer", "who": who, "to": to, "ends": ends, "asked": asked, "says": says, **more}


def trusts(**who):
    return {"do": "trusts", "who": who}


def unpair(who, of):
    return {"do": "unpair", "who": who, "of": of}


NEW_KEY_B = {"do": "new_key", "who": "b"}
BOTH = trusts(a=["b"], b=["a"])
STRANGER = [probes("b", "a", "refused"), offers("b", "a", "unauthorized", asked=False)]
PAIR_SCENARIOS = {
    "by_code": [
        *STRANGER, pairs("b", "a"), BOTH, probes("b", "a", "profile"), probes("a", "b", "profile"),
        offers("b", "a", "saved"), offers("a", "b", "saved"),
    ],
    "by_qr": [pairs("b", "a", "qr"), BOTH, probes("b", "a", "profile"), probes("a", "b", "profile"), offers("b", "a", "saved")],
    "it_gives_no_folder": [pairs("b", "a", "qr"), offers("b", "a", "user_declined", says="no"), {"do": "files", "who": {"a": 0}}],
    "it_is_kept_after_a_restart": [pairs("b", "a", "qr"), {"do": "restart", "who": "a"}, BOTH, probes("b", "a", "profile")],
    "the_one_who_joins_sees_another_number": [pairs("b", "a", ends="declined", says={"b": "no"}), trusts(a=[], b=[]), *STRANGER],
    "the_one_who_shows_the_code_sees_another_number": [pairs("b", "a", ends="declined", says={"a": "no"}), trusts(a=[], b=[]), *STRANGER],
    "a_wrong_fingerprint": [pairs("b", "a", "qr", ends="declined", says={"a": "no"}), trusts(a=[], b=[]), *STRANGER],
    "a_new_key_is_a_stranger": [pairs("b", "a", "qr"), NEW_KEY_B, *STRANGER, trusts(a=["old b"], b=[])],
    "a_new_key_is_never_trusted_for_its_name": [
        pairs("b", "a", "qr"), NEW_KEY_B,
        pairs("b", "a", "qr", ends="declined", warned=["a"]), trusts(a=["old b"], b=[]), *STRANGER,
        pairs("b", "a", "code", ends="declined", warned=["a"]), trusts(a=["old b"], b=[]),
    ],
    "the_one_who_joins_never_trusts_a_new_key_either": [
        pairs("a", "b", "qr"), NEW_KEY_B, pairs("a", "b", "qr", ends="key_changed"), trusts(a=["old b"]),
    ],
    "a_new_key_after_a_person_checked_it": [
        pairs("b", "a", "qr"), NEW_KEY_B, pairs("b", "a", says={"a": "replace"}, warned=["a"]), BOTH, probes("b", "a", "profile"),
    ],
    "another_device_of_that_name": [
        pairs("b", "a", "qr"), pairs("c", "a", "qr", label={"a": "the other one"}, warned=["a"]), trusts(a=["b", "c"], c=["a"]),
    ],
    "a_lost_device": [
        pairs("b", "a", "qr"), unpair("a", "b"), *STRANGER, NEW_KEY_B, *STRANGER, pairs("b", "a", "qr"), BOTH,
    ],
    "both_at_once": [{"do": "at_once", "steps": [pairs("b", "a", "qr"), pairs("a", "b", "qr")]}, BOTH],
    "two_with_one_code": [
        {"do": "at_once", "one_code": True, "wins": 1, "steps": [pairs("b", "a", label={"a": "1"}), pairs("c", "a", label={"a": "2"})]},
        {"do": "trusts", "count": {"a": 1}},
    ],
    "two_with_one_name": [
        {"do": "at_once", "wins": 1, "steps": [pairs("b", "a", "qr"), pairs("c", "a", "qr")]}, {"do": "trusts", "count": {"a": 1}},
    ],
    "unpaired": [
        pairs("b", "a", "qr"), unpair("a", "b"), trusts(a=[], b=["a"]), *STRANGER, offers("a", "b", "not_paired", asked=False),
        {"do": "restart", "who": "a"}, *STRANGER, pairs("b", "a", "qr"), BOTH, probes("b", "a", "profile"),
    ],
    "unpaired_while_a_file_arrives": [
        pairs("b", "a", "qr"), offers("b", "a", "cancelled", during=unpair("a", "b")), *STRANGER, {"do": "files", "who": {"a": 0}},
    ],
    "unpaired_while_a_file_leaves": [
        pairs("b", "a", "qr"), offers("a", "b", "cancelled", during=unpair("a", "b")), {"do": "files", "who": {"b": 0}},
    ],
    "unpaired_while_a_person_thinks": [
        pairs("b", "a", "qr"), offers("b", "a", "unauthorized", says="waits", during=unpair("a", "b")), {"do": "files", "who": {"a": 0}},
    ],
}  # fmt: skip
pair_message = {
    "type": "x-pair",
    "app": "Waft",
    "app_version": "2.0.0",
    "device_name": "Alex's laptop",
    "device_kind": "desktop",
}

FILES["pairing-v2.json"] = {
    "about": "Pairing (§11.3), an experiment that is off unless a person turns it on. `messages` is its one message. `scenarios` run on two or three devices with the implementation under test, over loopback. Every device hides from strangers and takes nothing from them. `conformance.md` says what each step means.",
    "messages": {
        "valid": [
            {"name": "with all labels", "message": pair_message},
            {"name": "without labels", "message": {"type": "x-pair"}},
            {"name": "a later kind of device", "message": change(pair_message, "device_kind", "later")},
            {"name": "with the proof of a link's secret", "message": {**pair_message, "auth": auth}},
        ],
        "malformed": [
            {"name": "a name that is too long", "message": change(pair_message, "device_name", "x" * 257)},
            {"name": "a name that is a number", "message": change(pair_message, "device_name", 5)},
            {"name": "a proof without mac", "message": {**pair_message, "auth": {"token_id": "0011223344556677"}}},
        ],
    },
    "names": {"a": "Alex's desk", "b": "Sam's phone", "c": "sam's PHONE"},
    "scenarios": [{"name": name, "steps": steps} for name, steps in PAIR_SCENARIOS.items()],
}


# --- §11.5 x-preview ----------------------------------------------------------

PREVIEW_BYTES = 40960


def png_chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


def png(width, height, *before_idat, idat=True, real=False):
    """A PNG header. `real`: a whole 1x1 grey picture that any decoder shows."""
    ihdr = png_chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 0, 0, 0, 0))
    body = zlib.compress(b"\x00\x80") if real else b""
    tail = (png_chunk(b"IDAT", body) if idat else b"") + png_chunk(b"IEND", b"")
    return b"\x89PNG\r\n\x1a\n" + ihdr + b"".join(before_idat) + tail


def jpeg(width, height, *segments, fill=b""):
    app0 = b"\xff\xe0" + struct.pack(">H", 16) + b"JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00"
    sof = (
        b"\xff"
        + fill
        + b"\xc0"
        + struct.pack(">HBHHB", 17, 8, height, width, 3)
        + bytes([1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1])
    )
    sos = b"\xff\xda" + struct.pack(">H", 12) + bytes([3, 1, 0, 2, 0x11, 3, 0x11, 0, 63, 0])
    return b"\xff\xd8" + app0 + b"".join(segments) + sof + sos + b"\xff\xd9"


def riff(*chunks):
    body = b"WEBP"
    for kind, data in chunks:
        body += kind + struct.pack("<I", len(data)) + data + b"\x00" * (len(data) % 2)
    return b"RIFF" + struct.pack("<I", len(body)) + body


def vp8(width, height):
    return b"VP8 ", b"\x00\x00\x00\x9d\x01\x2a" + struct.pack("<HH", width, height) + b"\x00" * 8


def vp8l(width, height):
    return b"VP8L", b"\x2f" + struct.pack("<I", (width - 1) | (height - 1) << 14) + b"\x00" * 4


def vp8x(width, height, flags=0):
    return b"VP8X", bytes([flags, 0, 0, 0]) + (width - 1).to_bytes(3, "little") + (height - 1).to_bytes(3, "little")


def picture(name, data, pad_to=None, **expected):
    case = {"name": name, "hex": data.hex()}
    if pad_to:
        case["pad_to"] = pad_to  # zero bytes after `hex`, up to this many in all
    return case | {"expected": expected}


def shown(format, width, height):
    return {"format": format, "width": width, "height": height}


PICTURES = [
    picture("a whole PNG of one pixel", png(1, 1, real=True), **shown("png", 1, 1)),
    picture("a PNG of the most pixels, 8192 by 512", png(8192, 512), **shown("png", 8192, 512)),
    picture("a PNG of the most bytes", png(2, 2), pad_to=PREVIEW_BYTES, **shown("png", 2, 2)),
    picture("a PNG with a chunk before its data", png(16, 16, png_chunk(b"tEXt", b"a\x00b")), **shown("png", 16, 16)),
    picture("a JPEG", jpeg(64, 48), **shown("jpeg", 64, 48)),
    picture("a JPEG with fill bytes before a marker", jpeg(640, 480, fill=b"\xff\xff"), **shown("jpeg", 640, 480)),
    picture("a JPEG with a segment before its frame", jpeg(10, 20, b"\xff\xfe" + struct.pack(">H", 5) + b"abc"), **shown("jpeg", 10, 20)),
    picture("a lossy WebP", riff(vp8(64, 48)), **shown("webp", 64, 48)),
    picture("a lossless WebP", riff(vp8l(2, 3)), **shown("webp", 2, 3)),
    picture("an extended WebP that holds one picture", riff(vp8x(100, 50), vp8(100, 50)), **shown("webp", 100, 50)),
    picture("an extended WebP with a chunk before its picture", riff(vp8x(4, 4), (b"ALPH", b"\x00" * 4), vp8l(4, 4)), **shown("webp", 4, 4)),
    # A pixel bomb: a few bytes that declare more pixels than any memory holds.
    picture("a PNG header of 100000 by 100000 pixels", png(100000, 100000), reason="too_large"),
    picture("a JPEG header of 65535 by 65535 pixels", jpeg(65535, 65535), reason="too_large"),
    picture("a WebP header of 16384 by 16384 pixels", riff(vp8x(16384, 16384), vp8l(16384, 16384)), reason="too_large"),
    picture("a PNG one pixel too wide", png(8193, 1), reason="too_large"),
    picture("a PNG of one pixel too many, 4096 by 1025", png(4096, 1025), reason="too_large"),
    picture("a PNG one byte too long", png(2, 2), pad_to=PREVIEW_BYTES + 1, reason="too_large"),
    picture("an animated PNG", png(8, 8, png_chunk(b"acTL", struct.pack(">II", 1000, 0))), reason="too_large"),
    picture("an animated PNG of a pixel bomb", png(100000, 100000, png_chunk(b"acTL", struct.pack(">II", 2, 0))), reason="too_large"),
    picture("an animated WebP by its flag", riff(vp8x(8, 8, flags=0x02), (b"ANIM", b"\x00" * 6)), reason="too_large"),
    picture("an animated WebP by its frames alone", riff(vp8x(8, 8), (b"ANMF", b"\x00" * 16)), reason="too_large"),
    picture("SVG", b'<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>', reason="unsupported"),
    picture("SVG behind an XML declaration", b'<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg"/>', reason="unsupported"),
    picture("HTML", b"<!DOCTYPE html><html><script>alert(1)</script></html>", reason="unsupported"),
    picture("HTML after the first bytes of a PNG", b"\x89PNG<html></html>", reason="unsupported"),
    picture("GIF", b"GIF89a\x01\x00\x01\x00\x00\x00\x00;", reason="unsupported"),
    picture("nothing", b"", reason="unsupported"),
    picture("a PNG cut inside IHDR", png(1, 1)[:20], reason="unsupported"),
    picture("a PNG without data", png(1, 1, idat=False), reason="unsupported"),
    picture("a PNG of width 0", png(0, 1), reason="unsupported"),
    picture("a PNG whose chunk is longer than the file", png(1, 1)[:33] + struct.pack(">I", 2**31) + b"tEXt", reason="unsupported"),
    picture("a JPEG with its scan before its frame", b"\xff\xd8\xff\xda\x00\x02", reason="unsupported"),
    picture("a JPEG of height 0", jpeg(8, 0), reason="unsupported"),
    picture("a JPEG whose segment is longer than the file", b"\xff\xd8\xff\xe0\xff\xff\x00", reason="unsupported"),
    picture("a WebP whose first chunk is metadata", riff((b"EXIF", b"\x00" * 4), vp8(1, 1)), reason="unsupported"),
    picture("a lossy WebP without its start code", riff((b"VP8 ", b"\x00" * 14)), reason="unsupported"),
    # The canvas alone does not decide: a decoder may go by the picture inside.
    picture("an extended WebP whose picture is larger than its canvas", riff(vp8x(8, 8), vp8(8000, 8000)), reason="unsupported"),
    picture("an extended WebP without a picture", riff(vp8x(8, 8)), reason="unsupported"),
    picture("a JPEG whose frame segment is too short for its size", b"\xff\xd8\xff\xc0" + struct.pack(">HBHH", 7, 8, 16, 16) + b"\xff\xd9", reason="unsupported"),
]  # fmt: skip

request = {"type": "x-preview_request", "transfer_id": ID, "items": ["000001", "000007"]}
answer = {
    "type": "x-preview_data",
    "transfer_id": ID,
    "item_id": "000001",
    "format": "png",
    "width": 1,
    "height": 1,
    "data": base64.b64encode(png(1, 1, real=True)).decode(),
}
refusal = {"type": "x-preview_data", "transfer_id": ID, "item_id": "000007", "reason": "too_large"}


def stray_bits(text):
    """`text` with a bit set where its padding leaves bits that must be 0."""
    assert text.endswith("="), "no bits to set"
    last = text.rstrip("=")
    alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    return last[:-1] + alphabet[alphabet.index(last[-1]) | 1] + text[len(last) :]


FILES["preview-v2.json"] = {
    "about": "Previews (§11.5), an experiment that is off unless a person turns it on. `pictures` are files that a sender checks before it sends them as a preview, and a receiver before it shows one: `hex` is the file, then zero bytes up to `pad_to` where there is one. `expected` is the format, width and height that its header shows, or the `reason` of the refusal. `messages` are the two messages, well formed or malformed.",
    "max_bytes": PREVIEW_BYTES,
    "max_side": 8192,
    "max_pixels": 4194304,
    "max_items": 8,
    "pictures": PICTURES,
    "messages": {
        "valid": [
            {"name": "a request", "message": request},
            {"name": "a request of eight", "message": change(request, "items", [f"{i:06}" for i in range(8)])},
            {"name": "a preview", "message": answer},
            {"name": "a refusal", "message": refusal},
            {"name": "a refusal of a later code", "message": change(refusal, "reason", "later")},
            {"name": "a refusal with nulls for the picture", "message": refusal | {"data": None, "format": None, "width": None, "height": None}},
        ],
        "malformed": [
            {"name": "a request of nine, too many at once", "message": change(request, "items", [f"{i:06}" for i in range(9)])},
            {"name": "a request of none", "message": change(request, "items", [])},
            {"name": "a request that names an item twice", "message": change(request, "items", ["000001", "000001"])},
            {"name": "a request of a bad id", "message": change(request, "items", ["../a"])},
            {"name": "a preview and a reason", "message": answer | {"reason": "busy"}},
            {"name": "neither a preview nor a reason", "message": {k: v for k, v in refusal.items() if k != "reason"}},
            {"name": "a preview without its width", "message": {k: v for k, v in answer.items() if k != "width"}},
            {"name": "a preview of width 0", "message": change(answer, "width", 0)},
            {"name": "a preview wider than 8192", "message": change(answer, "width", 8193)},
            {"name": "a preview said to be SVG", "message": change(answer, "format", "svg")},
            {"name": "a preview that is not base64", "message": change(answer, "data", "<svg/>")},
            {"name": "a preview whose base64 has bits after its bytes", "message": change(answer, "data", stray_bits(answer["data"]))},
            {"name": "a preview of more than 40960 bytes", "message": change(answer, "data", "A" * 54620)},
        ],
    },
}  # fmt: skip


# --- metadata (§11.4) ---------------------------------------------------------

LINK = {"id": "1", "kind": "x-symlink", "path": "a/l", "x-target": "b"}
BESIDE = {"id": "1", "kind": "file", "path": "a/f", "size": 1}
FILES["metadata-v2.json"] = {
    "about": "The experiments x-exec-mode and x-symlink (§11.4), off unless a person turns them on. `targets` are "
    "[path, x-target] of a link: `fine` ones a receiver makes, `refused` ones it leaves out as `skipped`, each with the "
    "rule it breaks, with `max_path_bytes` 1024. `.peerdrop-partial` is the place of partial files of both reference "
    "peers. `chains` are offers of several links, with the paths that are refused. `malformed_items` are malformed "
    "even with both capabilities negotiated, and `well_formed_items` are not. `offers` hold a file beside a link: a "
    "`malformed` offer is refused whole, and a `well_formed` one leaves out only the ids in `skipped`. `exec` gives a file mode as sent, as "
    "octal, and the mode it gets with the execute bit.",
    "targets": {
        "fine": [
            ["a/l", "b"],
            ["a/b/l", "../c"],
            ["a/b/c/l", "../../d/e"],
            ["a/l", "x/y/z"],
            ["a/l", "\u65e5\u672c.txt"],
            ["a/l", "..."],
            ["a/l", "a..b"],
            ["a/b/l", "../.peerdrop-partialx"],
            ["a/b/l", ".."],
            ["a/l", LONGEST],
        ],
        "refused": [
            ["a/l", LONGEST + "y", 1],
            ["a/l", "a\\b", 1],
            ["a/l", "a\nb", 1],
            ["a/l", "a\x7fb", 1],
            ["a/l", "/etc/passwd", 2],
            ["a/l", "/a", 2],
            ["a/l", "C:/x", 2],
            ["a/l", "C:x", 2],
            ["a/l", "\\\\server\\x", 1],
            ["a/l", "a/", 3],
            ["a/l", "a//b", 3],
            ["a/l", "./a", 3],
            ["a/l", "a/./b", 3],
            ["a/l", ".", 3],
            ["a/l", "b/../c", 4],
            ["a/b/l", "../c/../d", 4],
            ["a/l", "b/..", 4],
            ["l", "b", 5],
            ["l", "..", 5],
            ["a/l", "..", 5],
            ["a/l", "../b", 5],
            ["a/b/l", "../..", 5],
            ["a/b/l", "../../../x", 5],
            ["a/l", ".peerdrop-partial", 6],
            ["a/l", ".peerdrop-partial/k/f", 6],
            ["a/b/l", "../.PeerDrop-Partial/x", 6],
            ["a/l", "b/.peerdrop-partial/k", 6],
            ["a/b/c/l", "../d/.PEERDROP-PARTIAL", 6],
        ],
    },
    "chains": [
        {"links": [["a/b/s", ".."], ["a/b/t", "s/../x"]], "refused": ["a/b/t"]},
        {"links": [["a/b/s", "../c"], ["a/b/t", "s/d"]], "refused": []},
        {"links": [["a/s", "b"], ["a/t", "s/../../x"]], "refused": ["a/t"]},
        {"links": [["a/b/s", ".."], ["a/t", "b/s/.peerdrop-partial/k"]], "refused": ["a/t"]},
    ],
    "malformed_items": [
        {"name": "x-exec on a folder", "item": {"id": "1", "kind": "dir", "path": "a", "x-exec": True}},
        {"name": "x-exec that is not true or false", "item": {"id": "1", "kind": "file", "path": "a", "x-exec": 1}},
        {"name": "x-exec that is text", "item": {"id": "1", "kind": "file", "path": "a", "x-exec": "true"}},
        {"name": "x-exec that is a list", "item": {"id": "1", "kind": "file", "path": "a", "x-exec": [True]}},
        {"name": "x-exec that is an object", "item": {"id": "1", "kind": "file", "path": "a", "x-exec": {}}},
        {"name": "x-exec false on a folder", "item": {"id": "1", "kind": "dir", "path": "a", "x-exec": False}},
        {"name": "x-exec on a link", "item": {**LINK, "x-exec": True}},
        {
            "name": "x-exec on a kind of a later version",
            "item": {"id": "1", "kind": "later", "path": "a", "x-exec": True},
        },
        {"name": "a link without x-target", "item": {k: v for k, v in LINK.items() if k != "x-target"}},
        {"name": "x-target on a file", "item": {"id": "1", "kind": "file", "path": "a", "x-target": "b"}},
        {"name": "x-target that is not text", "item": {**LINK, "x-target": 5}},
        {"name": "a link whose x-target is null", "item": {**LINK, "x-target": None}},
        {"name": "a link whose x-target is empty", "item": {**LINK, "x-target": ""}},
        {"name": "x-target of 4,097 characters", "item": {**LINK, "x-target": "b" * 4097}},
    ],
    "well_formed_items": [
        {
            "name": "x-exec null on a folder, as if left out",
            "item": {"id": "1", "kind": "dir", "path": "a", "x-exec": None},
        },
        {"name": "x-exec false on a file", "item": {"id": "1", "kind": "file", "path": "a", "x-exec": False}},
        {"name": "x-target null on a file", "item": {"id": "1", "kind": "file", "path": "a", "x-target": None}},
        {"name": "x-target of 4,096 characters, 8,192 bytes", "item": {**LINK, "x-target": "\u00e9" * 4096}},
    ],
    "offers": {
        "malformed": [
            {
                "name": "a file beside a link whose x-target is empty",
                "offer": {"type": "offer", "transfer_id": "t", "items": [BESIDE, {**LINK, "id": "2", "x-target": ""}]},
            },
        ],
        "well_formed": [
            {
                "name": "a file beside a link whose x-target is refused",
                "offer": {
                    "type": "offer",
                    "transfer_id": "t",
                    "items": [BESIDE, {**LINK, "id": "2", "x-target": "/etc/passwd"}],
                },
                "skipped": ["2"],
            },
        ],
    },
    "exec": [
        ["644", "755"],
        ["600", "700"],
        ["601", "700"],
        ["640", "750"],
        ["604", "705"],
        ["200", "200"],
        ["755", "755"],
        ["6644", "755"],
    ],
}


# --- compression (§11.6) ------------------------------------------------------
# Zstandard frames written by hand from RFC 8878, with raw and RLE blocks only, so no zstd library
# and no compressor version can change them.

KIB = 1024


def raw(data, last=False):
    return struct.pack("<I", len(data) << 3 | last)[:3] + data


def rle(byte, count, last=False):
    return struct.pack("<I", count << 3 | 1 << 1 | last)[:3] + byte


def zstd(*blocks, size=..., window_log=None, dictionary=None):
    """A frame (RFC 8878 §3.1.1). Without `window_log` it is a single segment, which needs `size`."""
    assert window_log is None or size is ..., "a size beside a window is not written here"
    fcs = b"" if size is ... else struct.pack("<Q", size)[: 1 if size < 256 else 4 if size < 2**32 else 8]
    fcs_flag = {0: 0, 1: 0, 4: 2, 8: 3}[len(fcs)]
    descriptor = fcs_flag << 6 | (window_log is None) << 5 | (dictionary is not None)
    window = b"" if window_log is None else bytes([(window_log - 10) << 3])
    return (
        b"\x28\xb5\x2f\xfd"
        + bytes([descriptor])
        + window
        + (bytes([dictionary]) if dictionary is not None else b"")
        + fcs
        + b"".join(blocks)
    )


def packed(name, whole, result, frame=None, size=..., asked=0, offset=0, trailer=None, more=b"", body_len=None):
    rest = whole[offset:]
    frame = zstd(raw(rest[:5]), rle(rest[-1:], len(rest) - 5, last=True), size=len(rest)) if frame is None else frame
    size = len(whole) if size is ... else size
    body_len = size - offset if body_len is None else body_len
    trailer = blake3(whole).digest() if trailer is None else trailer
    stream = header(offset, body_len, flags=1) + frame + trailer + more
    return {
        "name": name,
        "offered_size": size,
        "accepted_offset": asked,
        "whole_hex": whole.hex(),
        "stream_hex": stream.hex(),
        "result": result,
    }


loud = b"hello" + b"!" * 200
good_frame = zstd(raw(b"hello"), rle(b"!", 200, last=True), size=len(loud))
# 256 MiB of zeros in 2,048 RLE blocks: 8 KiB on the wire.
BOMB_BLOCKS = 2048
# A frame that holds nothing for the file (RFC 8878 §3.1.2), with 4 bytes of its own.
skippable = b"\x50\x2a\x4d\x18" + struct.pack("<I", 4) + b"skip"
bomb = zstd(*(rle(b"\0", 128 * KIB, last=n == BOMB_BLOCKS - 1) for n in range(BOMB_BLOCKS)), window_log=17)
FILES["compress-v2.json"] = {
    "about": "Compression (§11.6), an experiment that is off unless a person turns it on. Streams with mode 0 and flag 1, from the first byte to FIN, for item 1 of `transfer_id`, between peers that both list `x-compress-zstd`. The receiver asked for `accepted_offset`, and the file is `whole_hex`. The frames are written by hand with raw and RLE blocks: a receiver must take any valid frame within the rules, whoever made it. `bomb_bytes` is how much the zip bomb would make: a receiver fails it at once and never holds that much. `bad_headers` are a protocol error even with the capability: the connection closes with code 1.",
    "transfer_id": ID,
    "item_id": "1",
    "max_window_bytes": 8 * KIB * KIB,
    "bomb_bytes": BOMB_BLOCKS * 128 * KIB,
    "cases": [
        packed("a file that packs", loud, "saved"),
        packed("an empty file", b"", "saved", frame=zstd(raw(b"", last=True), size=0)),
        packed("raw blocks only", b"hello", "saved", frame=zstd(raw(b"hel"), raw(b"lo", last=True), size=5)),
        packed(
            "a frame that does not say its size",
            loud,
            "saved",
            frame=zstd(raw(b"hello"), rle(b"!", 200, last=True), window_log=10),
        ),
        packed(
            "a window of exactly 8 MiB",
            loud,
            "saved",
            frame=zstd(raw(b"hello"), rle(b"!", 200, last=True), window_log=23),
        ),
        packed("the rest of a file", loud, "saved", asked=100, offset=100),
        packed("the sender starts again from 0", loud, "saved", asked=100),
        packed("a zip bomb: 256 MiB from 8 KiB", loud, "not_received", frame=bomb),
        packed(
            "one byte more than offered",
            loud,
            "not_received",
            frame=zstd(raw(b"hello"), rle(b"!", 201, last=True), size=206),
        ),
        packed(
            "one byte less than offered",
            loud,
            "not_received",
            frame=zstd(raw(b"hello"), rle(b"!", 199, last=True), size=204),
        ),
        packed(
            "a frame that says it holds a terabyte",
            loud,
            "not_received",
            frame=zstd(raw(b"hello"), rle(b"!", 200, last=True), size=2**40),
        ),
        packed(
            "a window over 8 MiB",
            loud,
            "not_received",
            frame=zstd(raw(b"hello"), rle(b"!", 200, last=True), window_log=24),
        ),
        packed("the magic of a legacy frame (v0.7)", loud, "not_received", frame=b"\x27\xb5\x2f\xfd" + good_frame[4:]),
        packed("a skippable frame alone", b"", "not_received", frame=skippable),
        packed("a skippable frame before the frame", loud, "not_received", frame=skippable + good_frame),
        packed(
            "a frame that needs a dictionary",
            loud,
            "not_received",
            frame=zstd(raw(b"hello"), rle(b"!", 200, last=True), size=len(loud), dictionary=7),
        ),
        packed(
            "a second frame after the first", loud, "not_received", frame=good_frame + zstd(raw(b"", last=True), size=0)
        ),
        packed(
            "a reserved block type",
            loud,
            "not_received",
            frame=good_frame[:-4] + struct.pack("<I", 200 << 3 | 3 << 1 | 1)[:3] + b"!",
        ),
        packed("no frame at all", loud, "not_received", frame=b""),
        packed("the stream ends inside the frame", loud, "not_received", frame=good_frame[:-1], trailer=b""),
        packed("one byte after the trailer", loud, "not_received", more=b"\0"),
        packed(
            "a changed byte",
            loud,
            "hash_mismatch",
            frame=zstd(raw(b"hellp"), rle(b"!", 200, last=True), size=len(loud)),
        ),
        packed(
            "the digest of the packed bytes, not of the file",
            loud,
            "hash_mismatch",
            trailer=blake3(good_frame).digest(),
        ),
        packed("a length that is not the offered one", loud, "not_received", body_len=204),
    ],
    "bad_headers": [
        {"name": n, "stream_hex": s.hex()}
        for n, s in (
            ("flag 1 with an unknown length", header(0, UNKNOWN, flags=1)),
            ("flag 1 in mode 1", header(0, 16384, mode=1, flags=1)),
            ("flag 2", header(0, 5, flags=2)),
            ("flags 3", header(0, 5, flags=3)),
        )
    ],
}


# --- §11.8 x-relay-list -------------------------------------------------------

NOW = 1766102400
ENTRY_PREFIX = b"peerdrop x-relay-list entry v1\0"
RELAY_KEYS = [SigningKey(hashlib.sha256(f"peerdrop relay {n}".encode()).digest()) for n in (1, 2, 3)]
RELAY_KEYS.sort(key=lambda k: k.verify_key.encode())
R1, R2, R3 = RELAY_KEYS


def key_of(signer):
    return signer.verify_key.encode().hex()


def b64u(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def relay_body(signer=R1, **fields):
    body = {"key": key_of(signer), "url": "https://relay.example/", "signed": NOW - 60, "expires": NOW + 21540}
    body.update(fields)
    return {k: v for k, v in body.items() if v is not ...}


def relay_entry(body=None, signer=R1, text=None, prefix=ENTRY_PREFIX):
    """An entry over `text`, or over `body` as JSON. `signer` signs, whatever key the body names."""
    raw = text if text is not None else compact(relay_body(signer) if body is None else body)
    return {"body": b64u(raw), "sig": signer.sign(prefix + raw).signature.hex()}


def good_entry(name, body, now=NOW):
    return {"name": name, "now": now, "entry": relay_entry(body), "valid": True, "reads": body}


def bad_entry(name, entry, now=NOW):
    return {"name": name, "now": now, "entry": entry, "valid": False}


def bad_body(name, **fields):
    return bad_entry(name, relay_entry(relay_body(**fields)))


plain_body = relay_body(limits={"device_rate": 1048576, "total_rate": 5242880, "cap_left": 10737418240})
plain = relay_entry(plain_body)
plain_text = compact(plain_body)
flipped = dict(plain, sig=plain["sig"][:-1] + ("0" if plain["sig"][-1] != "0" else "1"))
twice = b'{"key":"' + key_of(R1).encode() + b'",' + compact(relay_body())[1:]
as_float = compact(relay_body()).replace(str(NOW - 60).encode(), str(NOW - 60).encode() + b".0")
long_body = relay_body(note="n" * 1024)

older = relay_entry(relay_body(signed=NOW - 3600, expires=NOW + 60))
newer = relay_entry(relay_body(signed=NOW - 60, expires=NOW + 60))
longer = relay_entry(relay_body(signed=NOW - 60, expires=NOW + 120))
greater = relay_entry(relay_body(signed=NOW - 60, expires=NOW + 120, url="https://z.example/"))
second = relay_entry(relay_body(R2, url="https://two.example:7443/"), R2)
third = relay_entry(relay_body(R3, url="https://three.example/"), R3)
ended = relay_entry(relay_body(R3, signed=NOW - 21600, expires=NOW), R3)
newer_forged = dict(relay_entry(relay_body(signed=NOW, url="https://evil.example/")), sig=second["sig"])


def by_key(*entries):
    return sorted(entries, key=lambda e: json.loads(base64.urlsafe_b64decode(e["body"] + "==="))["key"])


def merged(name, copies, result):
    return {"name": name, "now": NOW, "copies": copies, "result": by_key(*result)}


def copy_text(entries, **more):
    return compact({"type": "x-relay-list", "version": 1, "entries": entries} | more).decode()


def roles(name, read, given=...):
    return {"name": name, "now": NOW, "entry": relay_entry(relay_body(roles=given)), "roles": read}


seed = {
    "type": "x-relay-seed",
    "version": 1,
    "made": NOW,
    "files": ["https://example.org/peerdrop/relays.json"],
    "relays": ["https://relay.example/", "https://two.example:7443/"],
}
have = {"type": "x-relay-list_have", "have": {key_of(R1): NOW - 60}}
answer_entries = {"type": "x-relay-list_entries", "entries": [second], "want": [key_of(R1)]}
taken = {"type": "x-relay-list_taken", "taken": [key_of(R1)], "refused": {key_of(R2): "closed"}}

FILES["relay-list-v2.json"] = {
    "about": "The list of volunteer relays (§11.8), an experiment that is off unless a person turns it on. `keys` are three relays with the secret seeds of their Ed25519 keys, for a test that signs. `entries` are entries with whether each is valid at the time `now`, and, if so, the object that its body `reads` as. `merges` take `copies`, each a list of entries, and give `result` at `now`, whatever the order of the copies. `copies` are whole copies as text: `entries` is how many of its entries are valid at `now`, or `refused` says that the copy is refused whole. A copy with `repeat` is `start`, then `item` `count` times with commas between, then `end`. `differences` are what a relay that holds `held` answers to `have`. `seeds` are seeds to take and to refuse, with whether their relays are still used at `now`. `roles` are valid entries with the roles that each one has. `messages` are well formed or malformed.",
    "prefix_hex": ENTRY_PREFIX.hex(),
    "keys": [{"secret_seed": k.encode().hex(), "key": key_of(k)} for k in RELAY_KEYS],
    "entries": [
        good_entry("an entry with its limits", plain_body),
        good_entry("an entry without limits", relay_body()),
        good_entry("a port", relay_body(url="https://relay.example:7443/")),
        good_entry("a name of one label", relay_body(url="https://relay/")),
        good_entry("a field that this version does not know", relay_body(region="eu", later={"a": [1, 2]})),
        good_entry("limits that are null", relay_body(limits=None)),
        good_entry("one limit that is null, and one unknown", relay_body(limits={"device_rate": None, "burst": 7})),
        good_entry("signed 600 s after now", relay_body(signed=NOW + 600, expires=NOW + 700)),
        good_entry("its last second", relay_body(signed=NOW - 100, expires=NOW + 1)),
        good_entry("six hours exactly", relay_body(signed=NOW, expires=NOW + 21600)),
        good_entry("the greatest integer as a limit", relay_body(limits={"cap_left": MAX_INT})),
        bad_entry("a signature with one bit changed", flipped),
        bad_entry("signed by another key than it names", relay_entry(relay_body(R1), R2)),
        bad_entry("a signature over the body without the prefix", relay_entry(relay_body(), prefix=b"")),
        bad_entry(
            "a signature over the base64 text, not the bytes",
            dict(plain, sig=R1.sign(ENTRY_PREFIX + plain["body"].encode()).signature.hex()),
        ),
        bad_entry(
            "a body changed after it was signed",
            dict(plain, body=b64u(plain_text.replace(b"relay.example", b"other.example"))),
        ),
        bad_body("ended at this second", signed=NOW - 100, expires=NOW),
        bad_body("ended an hour ago", signed=NOW - 7200, expires=NOW - 3600),
        bad_body("six hours and one second", signed=NOW, expires=NOW + 21601),
        bad_body("ends when it was signed", signed=NOW, expires=NOW),
        bad_body("ends before it was signed", signed=NOW, expires=NOW - 1),
        bad_body("signed 601 s after now", signed=NOW + 601, expires=NOW + 700),
        bad_body("http", url="http://relay.example/"),
        bad_body("an IPv4 address", url="https://192.0.2.7/"),
        bad_body("an IPv6 address", url="https://[2001:db8::1]/"),
        bad_body("a last label that starts with a digit", url="https://relay.1example/"),
        bad_body("a path", url="https://relay.example/relay"),
        bad_body("no path", url="https://relay.example"),
        bad_body("a query", url="https://relay.example/?a=1"),
        bad_body("a capital letter in the name", url="https://Relay.example/"),
        bad_body("a user name", url="https://user@relay.example/"),
        bad_body("port 0", url="https://relay.example:0/"),
        bad_body("port 65536", url="https://relay.example:65536/"),
        bad_body("a port with a leading zero", url="https://relay.example:0443/"),
        bad_body("an empty port", url="https://relay.example:/"),
        bad_body("a label that starts with a hyphen", url="https://-relay.example/"),
        bad_body("an empty label", url="https://relay..example/"),
        bad_body("a label of 64 characters", url="https://" + "a" * 64 + ".example/"),
        bad_body("a url of more than 255 characters", url="https://" + ".".join(["a" * 60] * 4) + ".example:7443/"),
        bad_body("a key in capitals", key=key_of(R1).upper()),
        bad_body("a key that is short", key=key_of(R1)[:-2]),
        bad_body("no key", key=...),
        bad_body("no url", url=...),
        bad_body("no signed", signed=...),
        bad_body("no expires", expires=...),
        bad_body("a required field that is null", expires=None),
        bad_body("signed as text", signed=str(NOW)),
        bad_body("limits that are a list", limits=[]),
        bad_body("a limit as text", limits={"total_rate": "fast"}),
        bad_body("a limit over the greatest integer", limits={"cap_left": MAX_INT + 1}),
        bad_entry("an integer written with a point", relay_entry(text=as_float)),
        bad_entry("a field given twice", relay_entry(text=twice)),
        bad_entry("a body that is a list", relay_entry(text=b"[]")),
        bad_entry("a body that is not JSON", relay_entry(text=b"relay")),
        bad_entry("a byte order mark", relay_entry(text=b"\xef\xbb\xbf" + plain_text)),
        bad_entry("a body of more than 1024 bytes", relay_entry(long_body)),
        bad_entry("base64 with padding", dict(relay_entry(text=plain_text + b" "), body=b64u(plain_text + b" ") + "=")),
        bad_entry(
            "base64 with bits after its bytes",
            dict(plain, body=stray_bits(base64.b64encode(plain_text + b" ").decode()).rstrip("=")),
        ),
        bad_entry(
            "the standard alphabet of base64",
            {
                "body": "eyJrIjoi+/8ifQ",
                "sig": R1.sign(ENTRY_PREFIX + base64.b64decode("eyJrIjoi+/8ifQ==")).signature.hex(),
            },
        ),
        bad_entry("an empty body", {"body": "", "sig": R1.sign(ENTRY_PREFIX).signature.hex()}),
        bad_entry("a signature in capitals", dict(plain, sig=plain["sig"].upper())),
        bad_entry("a signature that is short", dict(plain, sig=plain["sig"][:-2])),
        bad_entry("an entry as a list", [plain["body"], plain["sig"]]),
        bad_entry("no signature", {"body": plain["body"]}),
        bad_entry("a body that is no text", {"body": 7, "sig": plain["sig"]}),
    ],
    "merges": [
        merged("nothing", [], []),
        merged("empty copies", [[], []], []),
        merged("one copy", [[newer]], [newer]),
        merged("the same copy twice", [[newer, second], [newer, second]], [newer, second]),
        merged("the entry signed later wins", [[older], [newer]], [newer]),
        merged("of two signed at once, the one that ends later wins", [[newer], [longer]], [longer]),
        merged("of two equal in both, the greater body wins", [[longer], [greater]], [greater]),
        merged("two relays, in the order of their keys", [[third], [second]], [second, third]),
        merged("three copies that overlap", [[older, second], [second, third], [third, newer]], [newer, second, third]),
        merged("an entry that has ended is dropped", [[newer, ended], [ended]], [newer]),
        merged("a forged later entry does not replace the true one", [[newer_forged], [older]], [older]),
        merged("an entry that is no object is passed over", [[7, {"body": "e30"}, newer]], [newer]),
    ],
    "copies": [
        {"name": "a copy", "now": NOW, "text": copy_text([newer, second]), "entries": 2},
        {"name": "an empty copy", "now": NOW, "text": copy_text([]), "entries": 0},
        {
            "name": "a field that this version does not know",
            "now": NOW,
            "text": copy_text([newer], made=NOW),
            "entries": 1,
        },
        {
            "name": "an entry that is not valid, among others",
            "now": NOW,
            "text": copy_text([flipped, ended, second]),
            "entries": 1,
        },
        {
            "name": "2048 entries",
            "now": NOW,
            "repeat": {
                "start": '{"type":"x-relay-list","version":1,"entries":[',
                "item": '{"body":"e30","sig":""}',
                "count": 2048,
                "end": "]}",
            },
            "entries": 0,
        },
        {
            "name": "2049 entries",
            "now": NOW,
            "repeat": {
                "start": '{"type":"x-relay-list","version":1,"entries":[',
                "item": '{"body":"e30","sig":""}',
                "count": 2049,
                "end": "]}",
            },
            "refused": True,
        },
        {
            "name": "more than 1048576 bytes",
            "now": NOW,
            "repeat": {
                "start": '{"type":"x-relay-list","version":1,"entries":[],"pad":[',
                "item": "0",
                "count": 524288,
                "end": "]}",
            },
            "refused": True,
        },
        {
            "name": "version 2",
            "now": NOW,
            "text": copy_text([newer]).replace('"version":1', '"version":2'),
            "refused": True,
        },
        {
            "name": "no version",
            "now": NOW,
            "text": compact({"type": "x-relay-list", "entries": [newer]}).decode(),
            "refused": True,
        },
        {
            "name": "another type",
            "now": NOW,
            "text": copy_text([newer]).replace('"x-relay-list"', '"x-relay-seed"'),
            "refused": True,
        },
        {
            "name": "entries that are an object",
            "now": NOW,
            "text": compact({"type": "x-relay-list", "version": 1, "entries": {}}).decode(),
            "refused": True,
        },
        {"name": "a list, not an object", "now": NOW, "text": "[]", "refused": True},
        {"name": "not JSON", "now": NOW, "text": "<html>", "refused": True},
    ],
    "differences": [
        {"name": "nothing held on either side", "held": [], "have": {}, "entries": [], "want": []},
        {
            "name": "a peer that holds nothing gets all",
            "held": by_key(newer, second),
            "have": {},
            "entries": by_key(newer, second),
            "want": [],
        },
        {"name": "the same on both sides", "held": [newer], "have": {key_of(R1): NOW - 60}, "entries": [], "want": []},
        {
            "name": "the relay holds a later one",
            "held": [newer],
            "have": {key_of(R1): NOW - 3600},
            "entries": [newer],
            "want": [],
        },
        {
            "name": "the peer holds a later one",
            "held": [older],
            "have": {key_of(R1): NOW - 60},
            "entries": [],
            "want": [key_of(R1)],
        },
        {
            "name": "each holds one that the other lacks",
            "held": [second],
            "have": {key_of(R3): NOW - 60},
            "entries": [second],
            "want": [key_of(R3)],
        },
    ],
    "seeds": [
        {"name": "a seed", "now": NOW, "seed": seed, "valid": True, "relays_used": True},
        {
            "name": "the last second of its relays",
            "now": NOW + 15551999,
            "seed": seed,
            "valid": True,
            "relays_used": True,
        },
        {"name": "after 180 days", "now": NOW + 15552000, "seed": seed, "valid": True, "relays_used": False},
        {"name": "files only", "now": NOW, "seed": change(seed, "relays", ...), "valid": True, "relays_used": True},
        {
            "name": "a field that this version does not know",
            "now": NOW,
            "seed": seed | {"note": "x"},
            "valid": True,
            "relays_used": True,
        },
        {"name": "version 2", "now": NOW, "seed": change(seed, "version", 2), "valid": False},
        {"name": "no made", "now": NOW, "seed": change(seed, "made", ...), "valid": False},
        {
            "name": "17 files",
            "now": NOW,
            "seed": change(seed, "files", [f"https://example.org/{n}.json" for n in range(17)]),
            "valid": False,
        },
        {
            "name": "a file by http",
            "now": NOW,
            "seed": change(seed, "files", ["http://example.org/relays.json"]),
            "valid": False,
        },
        {
            "name": "a relay with a path",
            "now": NOW,
            "seed": change(seed, "relays", ["https://relay.example/a"]),
            "valid": False,
        },
        {
            "name": "a relay by its address",
            "now": NOW,
            "seed": change(seed, "relays", ["https://192.0.2.7/"]),
            "valid": False,
        },
    ],
    "roles": [
        roles("an entry without roles", ["relay"]),
        roles("both", ["relay", "rendezvous"], ["relay", "rendezvous"]),
        roles("no relay", ["rendezvous"], ["rendezvous"]),
        roles("one that this version does not know", ["relay", "later-role"], ["relay", "later-role"]),
        roles("one that is given twice", ["relay"], ["relay", "relay"]),
        roles("eight", [f"r{n}" for n in range(8)], [f"r{n}" for n in range(8)]),
        roles("nine", ["relay"], [f"r{n}" for n in range(9)]),
        roles("null", ["relay"], None),
        roles("an empty list", ["relay"], []),
        roles("text", ["relay"], "rendezvous"),
        roles("an object", ["relay"], {"rendezvous": True}),
        roles("a number among them", ["relay"], ["rendezvous", 7]),
        roles("a role that is no code", ["relay"], ["rendezvous", "Relay!"]),
        roles("a role of 65 characters", ["relay"], ["rendezvous", "r" * 65]),
        {
            "name": "the field given twice",
            "now": NOW,
            "entry": relay_entry(text=compact(relay_body(roles=["rendezvous"]))[:-1] + b',"roles":["rendezvous"]}'),
            "roles": ["relay"],
        },
    ],
    "messages": {
        "valid": [
            {"name": "what a peer holds", "message": have},
            {"name": "a peer that holds nothing", "message": change(have, "have", {})},
            {"name": "the difference", "message": answer_entries},
            {"name": "entries without want", "message": change(answer_entries, "want", ...)},
            {"name": "what a relay took", "message": taken},
            {"name": "nothing taken and nothing refused", "message": {"type": "x-relay-list_taken"}},
            {
                "name": "a reason that this version does not know",
                "message": change(taken, "refused", {key_of(R2): "later_reason"}),
            },
        ],
        "malformed": [
            {"name": "have that is a list", "message": change(have, "have", [])},
            {"name": "no have", "message": change(have, "have", ...)},
            {"name": "a key in capitals", "message": change(have, "have", {key_of(R1).upper(): NOW})},
            {"name": "a time as text", "message": change(have, "have", {key_of(R1): "now"})},
            {"name": "more than 512 keys", "message": change(have, "have", {f"{n:064x}": NOW for n in range(513)})},
            {"name": "no entries", "message": change(answer_entries, "entries", ...)},
            {
                "name": "an entry without its signature",
                "message": change(answer_entries, "entries", [{"body": plain["body"]}]),
            },
            {"name": "want with a short key", "message": change(answer_entries, "want", ["ab"])},
            {"name": "want with a key twice", "message": change(answer_entries, "want", [key_of(R1), key_of(R1)])},
            {"name": "taken that is an object", "message": change(taken, "taken", {})},
            {"name": "a reason with a space", "message": change(taken, "refused", {key_of(R2): "not now"})},
        ],
    },
}


# --- §11.9 x-small-batch ------------------------------------------------------

MAX_BATCH_ITEM = 256 * KIB
BATCH_ID = "batch-0"
BATCH_HEADER = header(0, UNKNOWN, iid=BATCH_ID.encode(), mode=2, flags=0)
BATCH_SENTINEL = b"\x00\x00"


def batch_record(iid, data, file_len=None, trailer=None):
    raw_id = iid.encode() if isinstance(iid, str) else iid
    length = len(data) if file_len is None else file_len
    digest = blake3(data).digest() if trailer is None else trailer
    return lp(raw_id) + struct.pack(">Q", length) + data + digest


def batch_item(
    iid,
    size,
    *,
    blake3_hex=None,
    accepted_offset=0,
    ranged=False,
    kind="file",
    stopped=None,
    save_error=None,
):
    item = {"id": iid, "kind": kind, "size": size}
    if blake3_hex is not None:
        item["blake3"] = blake3_hex
    if accepted_offset:
        item["accepted_offset"] = accepted_offset
    if ranged:
        item["ranged"] = True
    if stopped is not None:
        item["stopped"] = stopped
    if save_error is not None:
        item["save_error"] = save_error
    return item


def batch_case(name, offered_items, payload, expected, stream_outcome="ok", saved=None, stream_header=BATCH_HEADER):
    return {
        "name": name,
        "items": offered_items,
        "stream_hex": (stream_header + payload).hex(),
        "stream_outcome": stream_outcome,
        "expected": expected,
        "saved_hex": {k: v.hex() for k, v in (saved or {}).items()},
    }


b1, b2, b3 = b"hello", b"", b"world!"
r1, r2, r3 = batch_record("1", b1), batch_record("2", b2), batch_record("3", b3)
i1, i2, i3 = batch_item("1", len(b1)), batch_item("2", len(b2)), batch_item("3", len(b3))

FILES["small-batch-v2.json"] = {
    "about": "Small-file batching (§11.9), an experiment that is off unless a person turns it on. Streams with mode 2, flags 0, offset 0 and unknown body_len (2^64 - 1), between peers that both list `x-small-batch`. Each case gives the accepted `items`, the full `stream_hex` from PDD2 header to stream end, the `stream_outcome` (`ok`, `stopped` for fail-closed stream abort or truncation, `protocol_error` for connection close code 1), per-item `expected` outcomes (items never received remain `not_received`), and `saved_hex` for committed files. `bad_headers` are a connection protocol error (code 1) even with `x-small-batch` negotiated.",
    "transfer_id": ID,
    "batch_id": BATCH_ID,
    "max_batch_item": MAX_BATCH_ITEM,
    "layout": [
        ["magic", 0, "50444432"],
        ["mode", 4, "02"],
        ["flags", 5, "00"],
        ["tid_len", 6, "0024"],
        ["transfer_id", 8, ID.encode().hex()],
        ["iid_len", 44, "0007"],
        ["item_id", 46, BATCH_ID.encode().hex()],
        ["offset", 53, "0000000000000000"],
        ["body_len", 61, "ffffffffffffffff"],
    ],
    "header_hex": BATCH_HEADER.hex(),
    "cases": [
        batch_case("a single small file", [i1], r1 + BATCH_SENTINEL, {"1": "saved"}, "ok", {"1": b1}),
        batch_case(
            "three files including an empty file",
            [i1, i2, i3],
            r1 + r2 + r3 + BATCH_SENTINEL,
            {"1": "saved", "2": "saved", "3": "saved"},
            "ok",
            {"1": b1, "2": b2, "3": b3},
        ),
        batch_case(
            "an offered digest matches",
            [batch_item("1", len(b1), blake3_hex=DIGEST)],
            r1 + BATCH_SENTINEL,
            {"1": "saved"},
            "ok",
            {"1": b1},
        ),
        batch_case(
            "hash mismatch on the middle item keeps the others",
            [i1, batch_item("2", len(b3)), i3],
            r1 + batch_record("2", b3, trailer=bytes(32)) + r3 + BATCH_SENTINEL,
            {"1": "saved", "2": "hash_mismatch", "3": "saved"},
            "ok",
            {"1": b1, "3": b3},
        ),
        batch_case(
            "changed byte in the middle item keeps the others",
            [i1, batch_item("2", len(b1)), i3],
            r1 + batch_record("2", b"hellp", trailer=blake3(b1).digest()) + r3 + BATCH_SENTINEL,
            {"1": "saved", "2": "hash_mismatch", "3": "saved"},
            "ok",
            {"1": b1, "3": b3},
        ),
        batch_case(
            "offered blake3 mismatch fails the item",
            [batch_item("1", len(b1), blake3_hex=blake3(b"other").hexdigest()), i3],
            r1 + r3 + BATCH_SENTINEL,
            {"1": "hash_mismatch", "3": "saved"},
            "ok",
            {"3": b3},
        ),
        batch_case(
            "save error mid-batch is drained and keeps the others",
            [i1, batch_item("2", len(b3), save_error="not_saved"), i3],
            r1 + batch_record("2", b3) + r3 + BATCH_SENTINEL,
            {"1": "saved", "2": "not_saved", "3": "saved"},
            "ok",
            {"1": b1, "3": b3},
        ),
        batch_case(
            "cancelled item mid-batch is drained and keeps the others",
            [i1, batch_item("2", len(b3), stopped="cancelled"), i3],
            r1 + batch_record("2", b3) + r3 + BATCH_SENTINEL,
            {"1": "saved", "2": "cancelled", "3": "saved"},
            "ok",
            {"1": b1, "3": b3},
        ),
        batch_case(
            "paused item mid-batch is drained and keeps the others",
            [i1, batch_item("2", len(b3), stopped="paused"), i3],
            r1 + batch_record("2", b3) + r3 + BATCH_SENTINEL,
            {"1": "saved", "2": "paused", "3": "saved"},
            "ok",
            {"1": b1, "3": b3},
        ),
        batch_case(
            "duplicate stopped item stops the batch fail-closed",
            [i1, batch_item("2", len(b3), stopped="cancelled"), i3],
            r1 + batch_record("2", b3) + batch_record("2", b3) + r3 + BATCH_SENTINEL,
            {"1": "saved", "2": "cancelled", "3": "not_received"},
            "stopped",
            {"1": b1},
        ),
        batch_case(
            "stopped item with wrong file_len stops the batch fail-closed",
            [i1, batch_item("2", len(b3), stopped="cancelled"), i3],
            r1
            + lp(b"2")
            + struct.pack(">Q", len(b3) + 1)
            + b3
            + b"!"
            + blake3(b3 + b"!").digest()
            + r3
            + BATCH_SENTINEL,
            {"1": "saved", "2": "cancelled", "3": "not_received"},
            "stopped",
            {"1": b1},
        ),
        batch_case(
            "truncated mid-file keeps already-committed items",
            [i1, batch_item("2", len(b1)), i3],
            r1 + lp(b"2") + struct.pack(">Q", len(b1)) + b1[:2],
            {"1": "saved", "2": "not_received", "3": "not_received"},
            "stopped",
            {"1": b1},
        ),
        batch_case(
            "truncated inside trailer keeps already-committed items",
            [i1, batch_item("2", len(b1))],
            r1 + lp(b"2") + struct.pack(">Q", len(b1)) + b1 + blake3(b1).digest()[:16],
            {"1": "saved", "2": "not_received"},
            "stopped",
            {"1": b1},
        ),
        batch_case(
            "truncated before sentinel keeps already-committed items",
            [i1],
            r1,
            {"1": "saved"},
            "stopped",
            {"1": b1},
        ),
        batch_case(
            "truncated inside sentinel keeps already-committed items",
            [i1],
            r1 + b"\x00",
            {"1": "saved"},
            "stopped",
            {"1": b1},
        ),
        batch_case(
            "duplicate item_id stops the batch fail-closed",
            [i1, i3],
            r1 + r1 + r3 + BATCH_SENTINEL,
            {"1": "saved", "3": "not_received"},
            "stopped",
            {"1": b1},
        ),
        batch_case(
            "unknown item_id stops the batch fail-closed",
            [i1, i3],
            r1 + batch_record("99", b"bad") + r3 + BATCH_SENTINEL,
            {"1": "saved", "3": "not_received"},
            "stopped",
            {"1": b1},
        ),
        batch_case(
            "file_len smaller than offered size stops the batch",
            [i1, i3],
            lp(b"1") + struct.pack(">Q", 4) + b"hell" + blake3(b"hell").digest() + r3 + BATCH_SENTINEL,
            {"1": "not_received", "3": "not_received"},
            "stopped",
        ),
        batch_case(
            "file_len larger than offered size stops the batch",
            [i1, i3],
            lp(b"1") + struct.pack(">Q", 6) + b"hello!" + blake3(b"hello!").digest() + r3 + BATCH_SENTINEL,
            {"1": "not_received", "3": "not_received"},
            "stopped",
        ),
        batch_case(
            "oversized item over 256 KiB stops before reading body",
            [batch_item("1", MAX_BATCH_ITEM + 1)],
            lp(b"1") + struct.pack(">Q", MAX_BATCH_ITEM + 1),
            {"1": "not_received"},
            "stopped",
        ),
        batch_case(
            "item accepted with non-zero offset is refused in a batch",
            [batch_item("1", len(b1), accepted_offset=3)],
            r1 + BATCH_SENTINEL,
            {"1": "not_received"},
            "stopped",
        ),
        batch_case(
            "item accepted with ranges is refused in a batch",
            [batch_item("1", len(b1), blake3_hex=DIGEST, ranged=True)],
            r1 + BATCH_SENTINEL,
            {"1": "not_received"},
            "stopped",
        ),
        batch_case(
            "item without offered size is refused in a batch",
            [batch_item("1", None)],
            r1 + BATCH_SENTINEL,
            {"1": "not_received"},
            "stopped",
        ),
        batch_case(
            "empty batch with sentinel immediately is a protocol error",
            [i1],
            BATCH_SENTINEL,
            {"1": "not_received"},
            "protocol_error",
        ),
        batch_case(
            "trailing byte after sentinel is a protocol error",
            [i1],
            r1 + BATCH_SENTINEL + b"\x00",
            {"1": "saved"},
            "protocol_error",
            {"1": b1},
        ),
        batch_case(
            "record iid_len over 64 is a protocol error",
            [i1],
            lp(b"x" * 65) + struct.pack(">Q", 0) + blake3(b"").digest() + BATCH_SENTINEL,
            {"1": "not_received"},
            "protocol_error",
        ),
        batch_case(
            "record item_id with invalid character is a protocol error",
            [i1],
            lp(b"a b") + struct.pack(">Q", 0) + blake3(b"").digest() + BATCH_SENTINEL,
            {"1": "not_received"},
            "protocol_error",
        ),
    ],
    "bad_headers": [
        {"name": n, "stream_hex": s.hex()}
        for n, s in (
            ("mode 2 with known body_len", header(0, 5, iid=BATCH_ID.encode(), mode=2)),
            ("mode 2 with zero body_len", header(0, 0, iid=BATCH_ID.encode(), mode=2)),
            ("mode 2 with non-zero offset", header(1, UNKNOWN, iid=BATCH_ID.encode(), mode=2)),
            ("mode 2 with zstd flag 1", header(0, UNKNOWN, iid=BATCH_ID.encode(), mode=2, flags=1)),
            ("mode 2 with flag 2", header(0, UNKNOWN, iid=BATCH_ID.encode(), mode=2, flags=2)),
            ("mode 3", header(0, UNKNOWN, iid=BATCH_ID.encode(), mode=3)),
        )
    ],
}


# --- what to do with a saved text (§11.10) -------------------------------------

NOTE = "Caf\u00e9 \u2615\n".encode()
SITE = b"https://example.invalid/notes"


def note(name, data, intent, action, fill_to=None, **fields):
    size = max(len(data), fill_to or 0)
    item = {"id": "1", "kind": "file", "path": "message.txt", "size": size, "mime": "text/plain"}
    item = {k: v for k, v in (item | {"x-text-intent": intent} | fields).items() if v is not ...}
    return {
        "name": name,
        "item": item,
        "hex": data.hex(),
        **({"fill_to": fill_to} if fill_to else {}),
        "action": action,
    }


HINTED = {"id": "1", "kind": "file", "path": "message.txt", "x-text-intent": "text"}
FILES["text-intent-v2.json"] = {
    "about": "The experiment x-text-intent (§11.10), off unless a person turns it on. `texts` are items, the bytes that "
    "were saved (`hex`, then the letter x up to `fill_to` bytes), and the `action` whose button a receiver may offer, or "
    "null for none. Nothing happens before a person presses it. `malformed_items` are malformed even with the "
    "capability negotiated, and `well_formed_items` are not.",
    "texts": [
        note("a text", NOTE, "text", "text"),
        note("a text to copy", NOTE, "clipboard", "clipboard"),
        note("a link", SITE, "url", "url"),
        note("a link without a path", b"https://example.invalid", "url", "url"),
        note("a link with a name of three parts", b"https://a.b2.example/", "url", "url"),
        note("a link sent as a text", SITE, "text", "text"),
        note("no hint", SITE, ..., None),
        note("a hint of null", NOTE, None, None),
        note("a later hint", NOTE, "later", None),
        note("no media type", NOTE, "text", None, mime=...),
        note("another media type", NOTE, "text", None, mime="text/html"),
        note("no size", NOTE, "text", None, size=...),
        note("another size", NOTE, "text", None, size=len(NOTE) - 1),
        note("an empty text", b"", "text", None),
        note("the longest text", b"", "text", "text", fill_to=65536),
        note("a text one byte too long", b"", "text", None, fill_to=65537),
        note("a text with a zero byte", b"a\0b", "clipboard", None),
        note("a text that is not UTF-8", b"\xc0\x80", "clipboard", None),
        note("the longest link", SITE, "url", "url", fill_to=2048),
        note("a link one byte too long", SITE, "url", None, fill_to=2049),
        note("a link over http", b"http://example.invalid", "url", None),
        note("a link to a file", b"file:///item", "url", None),
        note("a link that runs a script", b"javascript:alert(1)", "url", None),
        note("a link with a user name", b"https://example.invalid@other.invalid", "url", None),
        note("a link with a port", b"https://example.invalid:8443/", "url", None),
        note("a link with a query", SITE + b"?a=b", "url", None),
        note("a link with a fragment", SITE + b"#a", "url", None),
        note("a link with an escape", SITE + b"/%2e", "url", None),
        note("a link with a backslash", SITE + b"\\next", "url", None),
        note("a link with a new line", SITE + b"\n", "url", None),
        note("a link behind a byte order mark", b"\xef\xbb\xbf" + SITE, "url", None),
        note("a link with capitals in its name", b"https://Example.invalid", "url", None),
        note("a link with other letters in its name", "https://ex\u0430mple.invalid".encode(), "url", None),
        note("a link to an address", b"https://127.0.0.1/", "url", None),
        note("a link to a name of one part", b"https://localhost/", "url", None),
        note("a link with an empty part in its name", b"https://a..invalid/", "url", None),
        note("a link with a name part of 63 letters", b"https://" + b"a" * 63 + b".invalid", "url", "url"),
        note("a link with a name part of 64 letters", b"https://" + b"a" * 64 + b".invalid", "url", None),
    ],
    "malformed_items": [
        {"name": "a hint on a folder", "item": HINTED | {"kind": "dir"}},
        {"name": "a hint on a kind of later", "item": HINTED | {"kind": "later"}},
        {"name": "a hint that is no code", "item": HINTED | {"x-text-intent": "OPEN!"}},
        {"name": "an empty hint", "item": HINTED | {"x-text-intent": ""}},
        {"name": "a hint of 65 letters", "item": HINTED | {"x-text-intent": "a" * 65}},
        {"name": "a hint that is not text", "item": HINTED | {"x-text-intent": ["text"]}},
    ],
    "well_formed_items": [
        {"name": "a hint", "item": HINTED},
        {"name": "a later hint", "item": HINTED | {"x-text-intent": "later"}},
        {"name": "a hint of null on a folder, as if left out", "item": HINTED | {"kind": "dir", "x-text-intent": None}},
    ],
}  # fmt: skip


# --- §11.11 x-peerdrop-hold ---------------------------------------------------

HOLD_NOW = 1798736400000
DAY_MS = 86_400_000
PERMISSION_LABEL = b"peerdrop x-peerdrop-hold permission v1\0"
RESULT_LABEL = b"peerdrop x-peerdrop-hold result v1\0"
HR, HS, HH, HO = (SigningKey(hashlib.sha256(f"peerdrop hold {n}".encode()).digest()) for n in ("r", "s", "h", "other"))
ORDER = 2**252 + 27742317777372353535851937790883648493
IDENTITY = b"\x01" + bytes(31)
# A point of order 8, as libsodium lists it among those of small order.
EIGHTH = bytes.fromhex("c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a")


def permission_body(**fields):
    body = {
        "permission_id": "7Qm2xV9sKfLr4TzB1nWc8A",
        "recipient": key_of(HR),
        "sender": key_of(HS),
        "holder": "any",
        "max_sealed_bytes": 21474836480,
        "signed_ms": HOLD_NOW - DAY_MS,
        "expires_at_ms": HOLD_NOW + 29 * DAY_MS,
    }
    body.update(fields)
    return {k: v for k, v in body.items() if v is not ...}


def result_body(**fields):
    body = {
        "hold_id": "trial-01",
        "recipient": key_of(HR),
        "sender": key_of(HS),
        "sealed_blake3": DIGEST,
        "outcome": "saved",
        "signed_ms": HOLD_NOW,
    }
    body.update(fields)
    return {k: v for k, v in body.items() if v is not ...}


def hold_statement(body, signer=HR, label=PERMISSION_LABEL):
    raw = body if isinstance(body, bytes) else compact(body)
    return {"body": b64u(raw), "sig": signer.sign(label + raw).signature.hex()}


def scalar(n):
    return (n % ORDER).to_bytes(32, "little")


def odd_statement(key, secret, point, nonce, raw, label=PERMISSION_LABEL):
    """A signature with `point` as its R and S = nonce + k * secret, and k, the hash that ties them."""
    k = int.from_bytes(hashlib.sha512(point + key + label + raw).digest(), "little") % ORDER
    return {"body": b64u(raw), "sig": (point + scalar(nonce + k * secret)).hex()}, k


def multiple(nonce):
    return crypto_scalarmult_ed25519_base_noclamp(scalar(nonce))


def hr_secret():
    half = bytearray(hashlib.sha512(HR.encode()).digest()[:32])
    half[0] &= 248
    half[31] = half[31] & 127 | 64
    return int.from_bytes(half, "little")


def mixed_key(divisible):
    """HR's key plus a point of order 8. Its signature fits without the cofactor only if 8 divides k."""
    key = crypto_core_ed25519_add(HR.verify_key.encode(), EIGHTH)
    for n in itertools.count():
        raw = compact(permission_body(permission_id=f"mixed-{n}", recipient=key.hex()))
        made, k = odd_statement(key, hr_secret(), multiple(7), 7, raw)
        if (k % 8 == 0) == divisible:
            return key.hex(), raw, made


def small_key(key, nonce=7):
    """Under a key of small order, a signature that anybody can make: 8 divides k, so the key drops out."""
    for n in itertools.count():
        raw = compact(permission_body(permission_id=f"small-{n}", recipient=key.hex()))
        made, k = odd_statement(key, 0, multiple(nonce), nonce, raw)
        if k % 8 == 0:
            return key.hex(), made


def permission_case(name, statement, reads=None, recipient=None):
    case = {"name": name, "recipient": recipient or key_of(HR), "statement": statement, "valid": reads is not None}
    return case | ({"reads": reads} if reads else {})


def good_permission(name, **fields):
    body = permission_body(**fields)
    return permission_case(name, hold_statement(body), body)


def bad_permission(name, **fields):
    return permission_case(name, hold_statement(permission_body(**fields)))


def allows_case(name, allows, body=None, **placement):
    asked = {"sender": key_of(HS), "holder": key_of(HH), "sealed_bytes": 1000, "now_ms": HOLD_NOW} | placement
    statement = hold_statement(body or permission_body())
    return {"name": name, "recipient": key_of(HR), "statement": statement, "placement": asked, "allows": allows}


HELD = {k: v for k, v in result_body().items() if k in ("hold_id", "recipient", "sender", "sealed_blake3")}


def result_case(name, statement, outcome=None, **held):
    return {"name": name, "held": HELD | held, "statement": statement, "outcome": outcome}


def bad_result(name, **fields):
    return result_case(name, hold_statement(result_body(**fields), label=RESULT_LABEL))


named = permission_body(holder=key_of(HH))
usual = hold_statement(permission_body())
usual_raw = compact(permission_body())
usual_result = hold_statement(result_body(), label=RESULT_LABEL)
second = hold_statement(permission_body(permission_id="second", holder=key_of(HH)))
flip = dict(usual, sig=usual["sig"][:-1] + ("0" if usual["sig"][-1] != "0" else "1"))
signature = bytes.fromhex(usual["sig"])
unreduced = signature[:32] + (int.from_bytes(signature[32:], "little") + ORDER).to_bytes(32, "little")
largest = {
    "permission_id": "i" * 64,
    "holder": key_of(HH),
    "max_sealed_bytes": MAX_INT,
    "signed_ms": MAX_INT - 90 * DAY_MS,
    "expires_at_ms": MAX_INT,
}
later_key = largest | {"seal_key": DIGEST}
filled = 512 - len(compact(permission_body(**later_key, pad="")))
mixed_yes, mixed_no = mixed_key(True), mixed_key(False)
# The usual body, with R as the point of nothing: S alone carries the secret.
no_nonce, _ = odd_statement(HR.verify_key.encode(), hr_secret(), IDENTITY, 0, usual_raw)
MINUS_ONE = (2**255 - 20).to_bytes(32, "little")
LONG_IDENTITY = (2**255 - 18).to_bytes(32, "little")


# A length that leaves base64url with bits to spare.
second_any = hold_statement(permission_body(permission_id="second"))
spaced = hold_statement(usual_raw + b" " * (1 if len(usual_raw) % 3 == 0 else 0))


def hold_message(op, **fields):
    return {"type": "x-peerdrop-hold", "op": op} | fields


def allow(statement):
    return hold_message("allow", permission=statement)


def revoke(id):
    return hold_message("revoke", permission_id=id)


STORED, DENIED = hold_message("allow", state="stored"), hold_message("allow", state="denied")
REVOKED = hold_message("revoke", state="revoked")
USUAL_ID = permission_body()["permission_id"]


def conversation(name, usable, *steps):
    """Each step is a message, the reply to it, and how long after HOLD_NOW it comes."""
    steps = [{"now_ms": HOLD_NOW + (s[2] if len(s) > 2 else 0), "message": s[0], "reply": s[1]} for s in steps]
    return {"name": name, "steps": steps, "usable": usable}


QUARTER = 900_000


def about(op, id="trial-01", sender=HS, **fields):
    return hold_message(op, hold_id=id, sender=key_of(sender), **fields)


def reserve(id="trial-01", sender=HS, **fields):
    asked = {"recipient": key_of(HR), "upload_id": f"up-{id}", "sealed_bytes": 1000, "expires_at_ms": HOLD_NOW + DAY_MS}
    asked |= {"permission": usual if sender is HS else strangers} | fields
    return about("reserve", id, sender, **{k: v for k, v in asked.items() if v is not ...})


def reserved(id="trial-01", at=0, ends=DAY_MS, sender=HS, op="reserve"):
    """The reply to a request that came `at` after HOLD_NOW, for a deadline `ends` after it."""
    times = {"reserve_until_ms": HOLD_NOW + min(at + QUARTER, ends), "expires_at_ms": HOLD_NOW + ends}
    return about(op, id, sender, state="reserved", standby=True, **times)


def answered(op, state, id="trial-01", sender=HS):
    return about(op, id, sender, state=state)


YES = {"word": "yes", "expires_at_ms": None}
strangers = hold_statement(permission_body(sender=key_of(HO)))
TOTALS = {"bytes": 10_000, "placements": 4, "strangers_bytes": None}


MANY = [SigningKey(hashlib.sha256(f"peerdrop hold stranger {n}".encode()).digest()) for n in range(4)]


def asks(n, id, size, address=None, *, says, after=0):
    """A step of `room`: the stranger number `n` sends a `reserve` from `address`. None: over a relay."""
    sender, ends = MANY[n], 2 * DAY_MS
    permission = hold_statement(permission_body(sender=key_of(sender), max_sealed_bytes=10_000))
    message = reserve(id, sender, sealed_bytes=size, expires_at_ms=HOLD_NOW + ends, permission=permission)
    reply = reserved(id, after, ends, sender) if says == "reserved" else answered("reserve", says, id, sender)
    return message, reply, after, {"from": key_of(sender)} | ({"address": address} if address else {})


def stops(n, id, *, says):
    return about("stop", id, MANY[n]), answered("stop", says, id, MANY[n]), 0, {"from": key_of(MANY[n])}


def room(name, *steps, totals=TOTALS, **more):
    """Each step is a message, the reply, how long after HOLD_NOW it comes, and what differs from the usual."""
    all_steps = []
    for message, reply, *rest in steps:
        after, other = (rest + [0, {}])[:2] if len(rest) != 1 else (rest[0], {})
        usual_step = {"from": key_of(HS), "now_ms": HOLD_NOW + after, "message": message, "app": YES, "free": 1_000_000}
        all_steps.append(usual_step | {"reply": reply} | other)
    return {"name": name, "totals": totals and totals | more, "steps": all_steps}


BY_STRANGER = {"from": key_of(HO)}
LETTERS = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
spare_bit = LETTERS[LETTERS.index(spaced["body"][-1]) + 1]
slashed = hold_statement(permission_body(later="\u07ff" * 3))
assert "_" in slashed["body"]


def under_small(name, key):
    peer, statement = small_key(key)
    return permission_case(name, statement, recipient=peer)


PROOF_LABEL = b"peerdrop x-peerdrop-hold proof v1\0"


def sealed_file(size, envelope):
    """Test keys only. The Rust HPKE test reproduces the fixed encapsulation from its ikm."""
    from cryptography.hazmat.primitives import hashes, hpke
    from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey
    from cryptography.hazmat.primitives.ciphers.aead import AESGCMSIV
    from cryptography.hazmat.primitives.kdf.hkdf import HKDF

    def length(raw):
        return len(raw).to_bytes(2) + raw

    def digest(raw):
        return blake3(raw).digest()

    def label(word):
        return b"peerdrop x-peerdrop-hold " + word + b" v1\0"

    sk = X25519PrivateKey.from_private_bytes(bytes(range(32)))
    pk = sk.public_key().public_bytes_raw()
    permit = permission_body(seal_key=pk.hex())
    signed = hold_statement(permit)
    block = 1 << 20
    count = (size + block - 1) // block
    source = b"\x4d" * size
    z = size + count * 16
    ends = HOLD_NOW + DAY_MS
    prefix = (
        label(b"placement")
        + bytes.fromhex(key_of(HS) + key_of(HH) + key_of(HR))
        + length(b"trial-01")
        + length(b"upload")
        + struct.pack(">QQ", z, ends)
        + length(compact(permit))
        + bytes.fromhex(signed["sig"])
    )
    c = digest(prefix)
    secret = bytes(range(32, 64))
    segments = []
    for i in range(count):
        aad = label(b"segment") + c + struct.pack(">QQQB", size, count, i, i == count - 1)
        key = HKDF(hashes.SHA256(), 44, c, aad).derive(secret)
        segments.append(AESGCMSIV(key[:32]).encrypt(key[32:], source[i * block : (i + 1) * block], aad))
    t = digest(b"".join(segments))
    info = digest(label(b"envelope") + c + t)
    record = (
        secret
        + size.to_bytes(8)
        + digest(source)
        + length(b"d")
        + length(b"i")
        + length("résumé".encode())
        + b"\x01"
        + bytes(8)
    ).ljust(512, b"\0")
    # PyCA deliberately exposes no fixed-randomness encryptor. Open the exact output of
    # hpke::single_shot_seal_with_rng with the test ikm below. Neither peer imports this script.
    ephemeral = "98a300999027ec7ab4e1ed2c0d39ce965d9d2dec29a0c88d4ab6cb527c588b7d"
    e = base64.b64decode(envelope)
    suite = hpke.Suite(hpke.KEM.X25519, hpke.KDF.HKDF_SHA256, hpke.AEAD.CHACHA20_POLY1305)
    assert suite.decrypt(e, sk, info) == record
    fields = dict(
        upload_id="upload",
        sealed_bytes=z,
        expires_at_ms=ends,
        context_blake3=c.hex(),
        sealed_blake3=t.hex(),
        envelope_blake3=digest(e).hex(),
    )
    result = result_body(sealed_blake3=t.hex())
    return b"".join(segments), {
        "about": "Test keys only. The file repeats byte 77. The test ephemeral ikm is input to DeriveKeyPair (RFC 9180 section 7.1.3), not a private key.",
        "size": size,
        "hold_id": "trial-01",
        "reservation": dict(
            holder=key_of(HH),
            hold_id="trial-01",
            upload_id="upload",
            sealed_bytes=z,
            expires_at_ms=ends,
            permission=signed,
        ),
        "permission": signed,
        "proof": hold_statement(fields, HS, PROOF_LABEL),
        "result": hold_statement(result, HR, RESULT_LABEL),
        "permission_signed_hex": (PERMISSION_LABEL + compact(permit)).hex(),
        "proof_signed_hex": (PROOF_LABEL + compact(fields)).hex(),
        "result_signed_hex": (RESULT_LABEL + compact(result)).hex(),
        "placement_hex": prefix.hex(),
        "context_blake3": c.hex(),
        "file_secret": secret.hex(),
        "segment_blake3": [digest(s).hex() for s in segments],
        "sealed_blake3": t.hex(),
        "plaintext_blake3": digest(source).hex(),
        "record_hex": record.hex(),
        "info_hex": info.hex(),
        "recipient_private": sk.private_bytes_raw().hex(),
        "ephemeral_ikm": (b"\x42" * 32).hex(),
        "ephemeral_private": ephemeral,
        "enc": e[:32].hex(),
        "envelope": envelope,
    }


def upload_frames(file):
    """The same sealed file, as an offer and in the hand-off messages."""
    item = {"kind": "file", "id": "0", "path": "0", "size": file["reservation"]["sealed_bytes"]}
    offer = {
        "type": "offer",
        "transfer_id": "attempt",
        "delivery_id": "upload",
        "x-peerdrop-hold": file["hold_id"],
        "items": [item],
    }
    digest = file["sealed_blake3"]
    commit = about(
        "commit",
        upload_id="upload",
        sealed_blake3=digest,
        envelope=file["envelope"],
        proof=file["proof"],
        standby=False,
    )
    fields = dict(upload_id="upload", expires_at_ms=file["reservation"]["expires_at_ms"])
    partial = about("reserve", state="partial", max_rate=16384, standby=True, **fields)
    held = about("commit", state="held", sealed_blake3=digest, **fields)
    return {
        "upload": [offer],
        "request": [commit, commit | {"standby": True}],
        "reply": [
            partial,
            # An older holder, which does not say that it knows standby.
            {k: v for k, v in partial.items() if k != "standby"},
            held,
            held | {"op": "status"},
            held | {"state": "standby"},
            held | {"op": "status", "state": "standby"},
            answered("stop", "pending"),
            answered("status", "dropped"),
            answered("commit", "unknown"),
        ],
        "malformed": [
            offer | {"items": [item | {"path": "private.txt"}]},
            offer | {"items": [item | {"seekable": False}]},
            offer | {"items": [item | {"size": 15}]},
            offer | {"items": [item | {"size": (2**20 + 16) * 2**32 + 1}]},
            partial | {"max_rate": 16383},
            held | {"sealed_blake3": "AB" * 32},
            commit | {"standby": "false"},
            partial | {"standby": 1},
        ],
    }


_, sealed = sealed_file(
    4 * 2**20 + 73,
    "rjvxzYfC0u0lr0oaI57tBKmQ8A50A+TIBlkn3gEP0XrJxaJR6Z9Wx7ej5d5Z836xz/DvNY6V4B//gU7vvrxTxBD4cJbbyLaGcBrmO0q5uED3VkRUqWMof7JMqEx48LXmK5LlohfI9AwoM6eM+dj9dfndSqLxuR7PC7mkVlTS90qwwYHVHanyVdJ7N+bRxhmYs3d6g33q8wjjq3YMm7Uz0mDNLUSMywEn1X1LYQEKTu9qvx9YUMfskjd8NSBKAineGV7HKcKGvjLG3J92I8l9bQx/Tn0FX/8iUGtt7zGUy6VmB5s+rftZ/VZ0tnUKdoqZdgVV/iFoPne+CJCOGqFBInC8lhWq6jJopOPB8ODJ4oYWBRixVH3lw8S3Y2Xb2MO4qoGOWdpII4BVOsJ9IFrYoOgAwIcuIsRXTqXAi4KxYptyY7CwzKoW7JXuH37BSxF8hdT/ye3aB71TWUHqybquub830eZXm5hZty82Z7koavFeJqD51lCSEN1UUJxzTLpGarsa92VFxSaASjliqaz3vk4nu3llPw+nYubJj4ZoPGA4chF6jBd4wRpZuN64QWS1h164abXKTOoCrPvfdnUWFl0IyN0P3UsrtELeHSLbq/CEeGX2qs1Dsvj67ljxFrTPtu0pck6FVqt7kcTtGyUbQtGbPI6oOndEbzdqReDfJGoPGETDPu1ST/FzscYioBJLz+kEGXZ6bB40uJD///bV3s71Eqk5nhmSOxZG+Jx9CLE=",
)
# The same for a file of 1,000 bytes.
small_bytes, small_file = sealed_file(
    1000,
    "rjvxzYfC0u0lr0oaI57tBKmQ8A50A+TIBlkn3gEP0Xo4NtxXQNqrUq8FHyO1RNJbFh1Kne4+qnWIaqhfzi9f8Xl2sDen/IsbWoVBvGpa3ZnPtRCg84aKD7tVjGFyumdHLuf/YMM64C7sCvRa8ewbABKGp2BO3ZEqSoAPDYfPLdOs8Zfg1mnkWHqZw8p8h7jdi92pHctAAGOfgbHg3gCnRGEYk593sTMSa3I7T8ZvMzGBl/I3uYYVjyp6LIpyrXn8rUdaKiIhjOZf9O/vRfO0/Y/pJzG3n7y050uCoL/c0saCrTBiin2NJn6xOd0EeY4t5sPUnOFBsyVDLy/egWFiTyglc44w6ojKF53MeajSm540DV/iGRjBQui/ujt63emLkCJehrQ968+zs7OVNCuxzw3w6iCH6geRcYeH5c4iafc/88x2Xdjz/frGmB0YpJulIejsofGo+PGa5D4eiM+Am7OaUhFtOIGoGHnPBLMvatHkBYZV75mbN2XeILtJgVyQqHGCK32FHfI5WiqIJUmKhbX7GMN+6/gfz4/xMAly8d1KeeOMaUA33y/yyTNS+BuyWbLrZYNdTBUBW8ZaP+1MdDnKaGPd7qQjQduBrKmuce+QyJq4rwieg2yX/f7Hj3ZTcseQ5bFJWoChE4MzKG2wgf6Qh12FRt2BEx+MX/bxTASFltRP6enahSzw2dg7s7TW6Xn9D3QIGchHOiJLLupR6Xc6MikY+gu+0tbGu/niX2s=",
)


def upload(name, *steps, **more):
    """Like `room`. A step is a message, or an offer and how much of the file has arrived when the stream ends."""
    case = room(name, *steps)
    for step in case["steps"]:
        if "offer" in step["message"]:
            step["upload"] = step.pop("message")
    return case | more


def offered(until=len(small_bytes), item={}, inverted=False, **fields):
    offer = upload_frames(small_file)["upload"][0] | fields
    offer["items"] = [offer["items"][0] | item]
    return {"offer": offer, "until": until, "inverted": inverted}


def kept(until=len(small_bytes), at=0):
    return {"accepted_from": at, "kept": until}


def has_copy(op, state, **fields):
    """A reply about a placement that has a file."""
    more = {"standby": True} if state == "partial" else {"sealed_blake3": small_file["sealed_blake3"]}
    return about(op, state=state, upload_id="upload", expires_at_ms=HOLD_NOW + DAY_MS) | more | fields


def evidence(**fields):
    return upload_frames(small_file)["request"][0] | fields


ASK = reserve(upload_id="upload", sealed_bytes=len(small_bytes), permission=small_file["permission"])
WHOLE = ((ASK, reserved()), (offered(), kept()))
HELD_NOW = (*WHOLE, (evidence(), has_copy("commit", "held")))
NO_UPLOAD = {"declined": True}


def present(id="trial-01", at=HH, signer=HS, permit=None, upload_id="upload", ends=HOLD_NOW + DAY_MS, **fields):
    """A request that brings a placement at the holder `at`. Nobody opens its envelope yet, so any one does."""
    permit = permit or bytes.fromhex(sealed["permission_signed_hex"])[len(PERMISSION_LABEL) :]
    signed = hold_statement(permit)
    z, envelope = sealed["reservation"]["sealed_bytes"], sealed["envelope"]
    context = b"peerdrop x-peerdrop-hold placement v1\0" + bytes.fromhex(key_of(signer) + key_of(at) + key_of(HR))
    for text in (id.encode(), upload_id.encode()):
        context += struct.pack(">H", len(text)) + text
    context += struct.pack(">QQH", z, ends, len(permit)) + permit + bytes.fromhex(signed["sig"])
    proof = dict(
        upload_id=upload_id,
        sealed_bytes=z,
        expires_at_ms=ends,
        context_blake3=blake3(context).hexdigest(),
        sealed_blake3=sealed["sealed_blake3"],
        envelope_blake3=blake3(base64.b64decode(envelope)).hexdigest(),
    )
    asked = dict(
        pickup_id="pickup", permission=signed, proof=hold_statement(proof, signer, PROOF_LABEL), envelope=envelope
    )
    return about("present", id, signer, **{k: v for k, v in (asked | fields).items() if v is not ...})


def ended(outcome, op="present", id="trial-01", at=0, sender=HS):
    fields = dict(sealed_blake3=sealed["sealed_blake3"], outcome=outcome, signed_ms=HOLD_NOW + at)
    result = hold_statement(result_body(hold_id=id, sender=key_of(sender), **fields), label=RESULT_LABEL)
    return about(op, id, sender, state="ended", result=result)


def pickup(name, *steps, live=None, known=(HS,), blocked=(), auto=True):
    """Each step is who asks, the message, the reply, and how long after HOLD_NOW it comes."""
    steps = [
        {"from": key_of(s[0]), "now_ms": HOLD_NOW + s[3] if len(s) > 3 else HOLD_NOW, "message": s[1], "reply": s[2]}
        for s in steps
    ]
    peers = {"known": [key_of(k) for k in known], "blocked": [key_of(k) for k in blocked]}
    return (
        {"name": name, "live": [sealed["permission"]] if live is None else live, "auto": auto}
        | peers
        | {"steps": steps}
    )


READY = answered("present", "ready")
for_named = compact(permission_body(permission_id="named", holder=key_of(HH), seal_key=sealed["enc"]))
altered = present()
altered["envelope"] = "A" + altered["envelope"][1:]
FILES["hold-v2.json"] = {
    "sealing": sealed,
    "upload_frames": upload_frames(sealed),
    "proof_label_hex": PROOF_LABEL.hex(),
    "about": "The three signed statements (permission, result and sender proof) of x-peerdrop-hold (§11.11), an experiment that is off unless a person turns it on. `keys` are test peers with the secret seeds of their Ed25519 keys. `permissions` are statements with whether each is a valid permission of `recipient`, and, if so, the object that its body `reads` as. `placements` are valid permissions with whether each `allows` one placement. `results` are statements with the `outcome` that each gives for the file `held`, or null for no result. In `signs` are bodies that a peer signs itself: with the fields in this order and no spaces it gets exactly this statement. `conversations` are requests that the paired `recipient` sends to the `sender`, who begins each conversation with nothing stored: `reply` is its answer at `now_ms` by its clock, null if it finishes the stream without one, or the text `malformed`. `usable` are the ids of the permissions that it may use after the last step. `rooms` are requests to the `holder`, who begins with nothing reserved and `totals` for what it takes (null: it holds nothing for others; `strangers_bytes` null: no senders that its person does not know; `strangers`, where it is there, has the limits that its app sets for those, and one that is missing is as without an app: `placements` in all, `sender_placements`, `address_placements` and `unknown_placements`, the same with `_bytes`, `address_bytes_per_day`, `unknown_bytes_per_day`, and `spread_when_half_full` for the fair share). It knows only the `sender`. In each step `from` is the peer at the other end, `app` what its app says if it is asked (`yes`, `full` or `denied`, and for a yes maybe an earlier deadline), `free` the bytes that are free on its disk, or null if it can not tell, and `reply` as above. A step with an `address` comes from there, and every other over a relay. One process answers all steps of a case with `strangers`. `pickups` are requests to the `recipient`, who begins with nothing saved or bound: `live` are the permissions that it gave and that have not ended, `known` and `blocked` the peers that its person knows or unpaired, `auto` whether its route policy is `auto`, and `steps` as in `rooms`. No offer follows a `ready`. `uploads` are for the `holder`, with `totals` and `steps` as in `rooms`. Its process starts again before each step, with what it has on disk. A step with `upload` in place of a `message` is an offer on the session of the last `reserve` before it. Of the file `upload_sealed_hex` (test keys only, sealed like the one in `sealing`) the bytes from the offset that the holder accepts to `until` arrive, then the stream ends cleanly (at the full size behind the §7.2 digest of all that arrived). With `inverted` each of these bytes arrives with all its bits flipped. The `reply` has that offset and how many bytes are `kept` on disk, or `declined`. A case with `needs` is only for a holder that has what it names.",
    "permission_label_hex": PERMISSION_LABEL.hex(),
    "result_label_hex": RESULT_LABEL.hex(),
    "keys": {
        n: {"secret_seed": k.encode().hex(), "peer_id": key_of(k)}
        for n, k in (("recipient", HR), ("sender", HS), ("holder", HH))
    },
    "permissions": [
        good_permission("for any holder"),
        good_permission("for one named holder", holder=key_of(HH)),
        good_permission("for 90 days", signed_ms=HOLD_NOW, expires_at_ms=HOLD_NOW + 90 * DAY_MS),
        good_permission("for a millisecond and a byte", expires_at_ms=HOLD_NOW - DAY_MS + 1, max_sealed_bytes=1),
        good_permission("the largest values", **largest),
        good_permission("the largest values and a later key for sealing", **later_key),
        good_permission("exactly 512 bytes", **later_key, pad="p" * filled),
        good_permission("a field that this version does not know", later="x"),
        good_permission("a later field that is null", later=None),
        permission_case("fields in another order, with spaces", hold_statement(json.dumps(dict(reversed(permission_body().items()))).encode()), permission_body()),
        permission_case("more fields in the statement", usual | {"note": [1]}, permission_body()),
        permission_case("a key with a part of order 8, where the part drops out", mixed_yes[2], json.loads(mixed_yes[1]), mixed_yes[0]),
        bad_permission("513 bytes", **later_key, pad="p" * (filled + 1)),
        bad_permission("explicit null seal_key", seal_key=None),
        bad_permission("uppercase seal_key", seal_key="F" * 64),
        bad_permission("short seal_key", seal_key="0" * 62),
        bad_permission("no holder", holder=...),
        bad_permission("a holder that is null", holder=None),
        bad_permission("Any in capitals", holder="Any"),
        bad_permission("an empty holder", holder=""),
        bad_permission("a list of holders", holder=[key_of(HH)]),
        bad_permission("a holder in capitals", holder=key_of(HH).upper()),
        bad_permission("the sender as holder", holder=key_of(HS)),
        bad_permission("the recipient as holder", holder=key_of(HR)),
        bad_permission("the recipient as sender", sender=key_of(HR)),
        bad_permission("the sender's and the recipient's ids swapped", sender=key_of(HR), recipient=key_of(HS)),
        bad_permission("another recipient in the body", recipient=key_of(HO)),
        bad_permission("no permission_id", permission_id=...),
        bad_permission("an empty permission_id", permission_id=""),
        bad_permission("a permission_id of 65 characters", permission_id="i" * 65),
        bad_permission("a permission_id with a space", permission_id="a b"),
        bad_permission("a permission_id with a line break", permission_id="a\n"),
        bad_permission("no sender", sender=...),
        bad_permission("no size", max_sealed_bytes=...),
        bad_permission("a size of 0", max_sealed_bytes=0),
        bad_permission("a size above 2^53 - 1", max_sealed_bytes=MAX_INT + 1),
        bad_permission("a size below 0", max_sealed_bytes=-1),
        bad_permission("a size as text", max_sealed_bytes="1000"),
        bad_permission("a size that is true", max_sealed_bytes=True),
        permission_case("a size written 5.0", hold_statement(usual_raw.replace(b"21474836480", b"5.0"))),
        permission_case("a time written -0", hold_statement(usual_raw.replace(str(HOLD_NOW - DAY_MS).encode(), b"-0"))),
        bad_permission("no signed_ms", signed_ms=...),
        bad_permission("no expires_at_ms", expires_at_ms=...),
        bad_permission("90 days and a millisecond", signed_ms=HOLD_NOW, expires_at_ms=HOLD_NOW + 90 * DAY_MS + 1),
        bad_permission("it ends when it starts", expires_at_ms=HOLD_NOW - DAY_MS),
        bad_permission("it ends before it starts", expires_at_ms=HOLD_NOW - 2 * DAY_MS),
        bad_permission("a later field that is an object", later={}),
        bad_permission("a later field that is a list", later=[]),
        bad_permission("a later field that is true", later=True),
        bad_permission("a later field that is a fraction", later=0.5),
        permission_case("holder twice", hold_statement(b'{"holder":"any",' + compact(named)[1:])),
        permission_case("an unknown field twice", hold_statement(b'{"later":"x","later":"x",' + usual_raw[1:])),
        permission_case("a byte order mark", hold_statement(b"\xef\xbb\xbf" + usual_raw)),
        permission_case("half a surrogate pair", hold_statement(b'{"later":"\\ud800",' + usual_raw[1:])),
        permission_case("bytes that are not UTF-8", hold_statement(b'{"later":"\xff",' + usual_raw[1:])),
        permission_case("a list of the values", hold_statement(compact(list(permission_body().values())))),
        permission_case("two objects", hold_statement(usual_raw + b"{}")),
        permission_case("signed by the sender", hold_statement(permission_body(), HS)),
        permission_case("signed under the label of a result", hold_statement(permission_body(), label=RESULT_LABEL)),
        permission_case("signed without a label", hold_statement(permission_body(), label=b"")),
        permission_case("a valid result", usual_result),
        permission_case("the signature of another permission", dict(usual, sig=hold_statement(named)["sig"])),
        permission_case("one bit of the signature changed", flip),
        permission_case("a signature in capitals", dict(usual, sig=usual["sig"].upper())),
        permission_case("a short signature", dict(usual, sig=usual["sig"][:-2])),
        permission_case("a statement as a list", [usual["body"], usual["sig"]]),
        permission_case("no signature", {"body": usual["body"]}),
        permission_case("no body", {"sig": usual["sig"]}),
        permission_case("an empty body", hold_statement(b"")),
        permission_case("a body with padding", dict(spaced, body=spaced["body"] + "=" * (-len(spaced["body"]) % 4))),
        permission_case("a body in the other base64 alphabet", dict(slashed, body=slashed["body"].replace("_", "/"))),
        permission_case("a body with bits after its bytes", dict(spaced, body=spaced["body"][:-1] + spare_bit)),
        permission_case("an S that is not reduced", dict(usual, sig=unreduced.hex())),
        permission_case("an R of small order", no_nonce),
        under_small("a key of order 1", IDENTITY),
        under_small("a key of order 1, written too long", LONG_IDENTITY),
        under_small("a key of order 2", MINUS_ONE),
        under_small("a key of order 4", bytes(32)),
        under_small("a key of order 8", EIGHTH),
        permission_case("a key with a part of order 8, which only the cofactor hides", mixed_no[2], recipient=mixed_no[0]),
        permission_case("a recipient that is no point", usual, recipient="02" + "00" * 31),
    ],
    "placements": [
        allows_case("any holder", True),
        allows_case("the named holder", True, named),
        allows_case("another holder than the named one", False, named, holder=key_of(HO)),
        allows_case("the sender as holder", False, holder=key_of(HS)),
        allows_case("the recipient as holder", False, holder=key_of(HR)),
        allows_case("another sender", False, sender=key_of(HO)),
        allows_case("the whole size", True, sealed_bytes=21474836480),
        allows_case("one byte too many", False, sealed_bytes=21474836481),
        allows_case("the last millisecond", True, now_ms=HOLD_NOW + 29 * DAY_MS - 1),
        allows_case("at its end", False, now_ms=HOLD_NOW + 29 * DAY_MS),
        allows_case("signed 10 minutes ahead of this clock", True, now_ms=HOLD_NOW - DAY_MS - 600_000),
        allows_case("signed more than 10 minutes ahead", False, now_ms=HOLD_NOW - DAY_MS - 600_001),
    ],
    "results": [
        *(result_case(o, hold_statement(result_body(outcome=o), label=RESULT_LABEL), o) for o in ("saved", "declined", "withdrawn")),
        result_case("a field that this version does not know", hold_statement(result_body(later="x"), label=RESULT_LABEL), "saved"),
        result_case("the largest values", hold_statement(result_body(hold_id="h" * 64, outcome="withdrawn", signed_ms=MAX_INT), label=RESULT_LABEL), "withdrawn", hold_id="h" * 64),
        bad_result("an outcome of a later version", outcome="received"),
        bad_result("an outcome in capitals", outcome="Saved"),
        bad_result("no outcome", outcome=...),
        bad_result("an outcome that is null", outcome=None),
        bad_result("no signed_ms", signed_ms=...),
        bad_result("no hold_id", hold_id=...),
        bad_result("another hold_id", hold_id="trial-02"),
        bad_result("another sender", sender=key_of(HO)),
        bad_result("another recipient in the body", recipient=key_of(HO)),
        bad_result("another file", sealed_blake3="0" * 64),
        bad_result("a digest in capitals", sealed_blake3=DIGEST.upper()),
        bad_result("more than 512 bytes", later="x" * 512),
        result_case("signed by the holder", hold_statement(result_body(), HH, RESULT_LABEL)),
        result_case("signed by the sender", hold_statement(result_body(), HS, RESULT_LABEL)),
        result_case("signed under the label of a permission", hold_statement(result_body())),
        result_case("a valid permission", usual),
        result_case("declined, changed to saved after signing", {"body": usual_result["body"], "sig": hold_statement(result_body(outcome="declined"), label=RESULT_LABEL)["sig"]}),
        result_case("for another recipient than the one asked", usual_result, recipient=key_of(HO)),
    ],
    "signs": {
        "permissions": [{"body": b, "statement": hold_statement(b)} for b in (permission_body(), named, permission_body(**largest))],
        "results": [{"body": b, "statement": hold_statement(b, label=RESULT_LABEL)} for b in (result_body(outcome=o) for o in ("saved", "declined", "withdrawn"))],
    },
    "conversations": [
        conversation("a permission", [USUAL_ID], (allow(usual), STORED)),
        conversation("the same one again, as after a lost reply", [USUAL_ID], (allow(usual), STORED), (allow(usual), STORED, DAY_MS)),
        conversation("taken back, twice", [], (allow(usual), STORED), (revoke(USUAL_ID), REVOKED), (revoke(USUAL_ID), REVOKED)),
        conversation("one that comes after it was taken back", [], (revoke(USUAL_ID), REVOKED), (allow(usual), DENIED)),
        conversation("one that comes again after it was taken back", [], (allow(usual), STORED), (revoke(USUAL_ID), REVOKED), (allow(usual), DENIED, DAY_MS)),
        conversation("one of two taken back", ["second"], (allow(usual), STORED), (allow(second), STORED), (revoke(USUAL_ID), REVOKED)),
        conversation("another statement under the same id", [USUAL_ID], (allow(usual), STORED), (allow(hold_statement(named)), DENIED)),
        conversation("for another sender", [], (allow(hold_statement(permission_body(sender=key_of(HO)))), DENIED)),
        conversation("signed by another peer than the one that brings it", [], (allow(hold_statement(permission_body(recipient=key_of(HO)), HO)), DENIED)),
        conversation("a signature that does not fit", [], (allow(flip), DENIED)),
        conversation("a result in its place", [], (allow(usual_result), DENIED)),
        conversation("texts that are no statement", [], (allow({"body": "", "sig": "x"}), DENIED)),
        conversation("the last millisecond, and then its end", [], (allow(usual), STORED, 29 * DAY_MS - 1), (allow(usual), DENIED, 29 * DAY_MS)),
        conversation("signed 10 minutes ahead of this clock", [USUAL_ID], (allow(usual), STORED, -DAY_MS - 600_000)),
        conversation("signed more than 10 minutes ahead", [], (allow(usual), DENIED, -DAY_MS - 600_001)),
        conversation("fields that this version does not know", [USUAL_ID], (allow(dict(usual, later=[1])) | {"later": {"a": 1}}, STORED)),
        conversation("null fields", [USUAL_ID], (allow(usual) | {"permission_id": None, "state": None}, STORED)),
        conversation("an op that this version does not know", [USUAL_ID], (allow(usual), STORED), (hold_message("later", permission_id=USUAL_ID), None)),
        conversation("malformed messages change nothing", [USUAL_ID], (allow(usual), STORED), *((m, "malformed") for m in (
            {"type": "x-peerdrop-hold"},
            {"type": "x-peerdrop-hold", "op": 1},
            hold_message("Allow", permission=usual),
            hold_message("allow"),
            allow(None),
            allow([usual["body"], usual["sig"]]),
            allow(usual["body"]),
            allow({"body": usual["body"]}),
            allow({"body": usual["body"], "sig": 1}),
            hold_message("revoke"),
            revoke(""),
            revoke(1),
            revoke("a b"),
            revoke("i" * 65),
            hold_message("later", permission_id=1),
            hold_message("later", state="No"),
        ))),
    ],
    "rooms": [
        room("room, how it is, and an end", (reserve(), reserved()), (about("status"), reserved(op="status"), 1000), (about("stop"), answered("stop", "stopped"), 2000), (about("status"), answered("status", "unknown"), 3000), (about("stop"), answered("stop", "unknown"), 4000)),
        room("the same request again, as after a lost reply", (reserve(), reserved()), (reserve(), reserved(), 600_000, {"app": {"word": "denied", "expires_at_ms": None}})),
        room("the last millisecond of a reservation, and then its end", (reserve(), reserved()), (about("status"), reserved(op="status"), QUARTER - 1), (about("status"), answered("status", "unknown"), QUARTER), (about("stop"), answered("stop", "unknown"), QUARTER)),
        room("the same request again after the reservation ended", (reserve(), reserved()), (reserve(), reserved(at=QUARTER), QUARTER), (reserve(), answered("reserve", "full"), 2 * QUARTER, {"app": {"word": "full", "expires_at_ms": None}})),
        room("other values under the same hold_id change nothing", (reserve(), reserved()), *((reserve(**other), answered("reserve", "denied"), 1000) for other in (
            {"sealed_bytes": 999}, {"upload_id": "another"}, {"expires_at_ms": HOLD_NOW + DAY_MS + 1}, {"permission": second_any}, {"recipient": key_of(HO)},
        )), (about("status"), reserved(op="status"), 1000)),
        room("a room that is not open", (reserve(), answered("reserve", "denied")), (about("status"), answered("status", "unknown")), (about("stop"), answered("stop", "unknown")), totals=None),
        room("the app says full, denied, and then yes", (reserve(), answered("reserve", "full"), 0, {"app": {"word": "full", "expires_at_ms": None}}), (reserve(), answered("reserve", "denied"), 1, {"app": {"word": "denied", "expires_at_ms": None}}), (reserve(), reserved(at=2), 2)),
        room("the app says yes twice, and the total in bytes fits one", (reserve(sealed_bytes=6000), reserved()), (reserve("trial-02", sealed_bytes=6000), answered("reserve", "full", "trial-02")), (about("stop"), answered("stop", "stopped")), (reserve("trial-02", sealed_bytes=6000), reserved("trial-02"))),
        room("exactly the total in bytes, and one more", (reserve(sealed_bytes=10_000), reserved()), (reserve("trial-02", sealed_bytes=1), answered("reserve", "full", "trial-02"))),
        room("the total of placements", (reserve(), reserved()), (reserve("trial-02"), reserved("trial-02")), (reserve("trial-03"), answered("reserve", "full", "trial-03")), (reserve("trial-03"), reserved("trial-03", at=QUARTER), QUARTER), placements=2),
        room("a disk with room for one", (reserve(), reserved(), 0, {"free": 1999}), (reserve("trial-02"), answered("reserve", "full", "trial-02"), 0, {"free": 1999}), (reserve("trial-02"), reserved("trial-02"), 0, {"free": 2000})),
        room("a disk whose free room is not known", (reserve(), answered("reserve", "full"), 0, {"free": None})),
        room("a size near the largest number", (reserve(), reserved()), (reserve("trial-02", sealed_bytes=MAX_INT, permission=hold_statement(permission_body(max_sealed_bytes=MAX_INT))), answered("reserve", "full", "trial-02"))),
        room("an earlier deadline of the app", (reserve(), reserved(ends=60_000), 0, {"app": {"word": "yes", "expires_at_ms": HOLD_NOW + 60_000}}), (reserve(), reserved(ends=60_000), 1), (reserve("trial-02"), reserved("trial-02"), 0, {"app": {"word": "yes", "expires_at_ms": HOLD_NOW + 2 * DAY_MS}})),
        room("a deadline after the end of the permission", (reserve(expires_at_ms=HOLD_NOW + 40 * DAY_MS), reserved(ends=29 * DAY_MS))),
        room("a deadline in more than 30 days", (reserve(expires_at_ms=HOLD_NOW + 40 * DAY_MS, permission=hold_statement(permission_body(expires_at_ms=HOLD_NOW + 80 * DAY_MS))), reserved(ends=30 * DAY_MS))),
        room("a deadline that is over", (reserve(expires_at_ms=HOLD_NOW), answered("reserve", "denied"))),
        room("a clock that was set back", (reserve(), reserved()), (about("status"), answered("status", "unknown"), -1), (reserve("trial-02", sealed_bytes=10_000), reserved("trial-02", at=-1), -1)),
        *(room(name, (reserve(**other), answered("reserve", "denied"))) for name, other in (
            ("a permission for another sender", {"permission": strangers}),
            ("a permission for another holder", {"permission": hold_statement(permission_body(holder=key_of(HO)))}),
            ("a permission for a smaller file", {"permission": hold_statement(permission_body(max_sealed_bytes=999))}),
            ("a permission of another recipient", {"recipient": key_of(HO)}),
            ("a permission that has ended", {"permission": hold_statement(permission_body(expires_at_ms=HOLD_NOW))}),
            ("a permission whose signature does not fit", {"permission": flip}),
        )),
        room("the name of another sender", (reserve(sender=HO), answered("reserve", "denied", sender=HO)), (reserve(), reserved()), (about("status"), answered("status", "unknown"), 0, BY_STRANGER), (about("stop"), answered("stop", "unknown"), 0, BY_STRANGER), (about("status"), reserved(op="status"))),
        room("two senders with the same hold_id", (reserve(), reserved()), (reserve(sender=HO), reserved(sender=HO), 0, BY_STRANGER), (about("stop", sender=HO), answered("stop", "stopped", sender=HO), 0, BY_STRANGER), (about("status"), reserved(op="status")), strangers_bytes=5000),
        room("a stranger while only known senders are taken", (reserve(sender=HO), answered("reserve", "denied", sender=HO), 0, BY_STRANGER)),
        room("strangers have their part of the bytes", (reserve(sender=HO, sealed_bytes=5001), answered("reserve", "full", sender=HO), 0, BY_STRANGER), (reserve(sender=HO, sealed_bytes=5000), reserved(sender=HO), 0, BY_STRANGER), (reserve(sealed_bytes=5000), reserved()), strangers_bytes=5000),
        room("a stranger has one placement, and its repeat is no second one", (reserve(sender=HO), reserved(sender=HO), 0, BY_STRANGER), (reserve("trial-02", sender=HO), answered("reserve", "full", "trial-02", HO), 0, BY_STRANGER), (reserve(sender=HO), reserved(sender=HO), 1, BY_STRANGER), strangers_bytes=5000),
        room("strangers have at most half of the placements", (reserve(sender=HO), answered("reserve", "full", sender=HO), 0, BY_STRANGER), (reserve(), reserved()), strangers_bytes=5000, placements=1),
        room("limits of the app: two placements and 3000 bytes for one sender", asks(0, "a", 1000, says="reserved"), asks(0, "b", 2001, says="full"), asks(0, "b", 2000, says="reserved"), asks(0, "c", 1, says="full"), asks(1, "a", 1, says="reserved"), strangers_bytes=10_000, placements=100, strangers={"sender_placements": 2, "sender_bytes": 3000, "unknown_placements": 9}),
        room("limits of the app: an address, and the first 64 bits of an IPv6 one", asks(0, "a", 1000, "2001:db8::1", says="reserved"), asks(1, "a", 1001, "2001:db8::ffff:2", says="full"), asks(1, "a", 1000, "2001:db8::ffff:2", says="reserved"), asks(2, "a", 1, "2001:db8::1", says="full"), asks(2, "a", 1, "2001:db8:0:1::1", says="reserved"), asks(3, "a", 2001, says="reserved"), strangers_bytes=10_000, placements=100, strangers={"address_placements": 9, "address_bytes": 2000}),
        room("limits of the app: all unknown addresses together", asks(0, "a", 1000, says="reserved"), asks(1, "a", 1001, says="full"), asks(1, "a", 999, says="reserved"), asks(2, "a", 1, says="reserved"), asks(3, "a", 1, says="full"), asks(3, "a", 2001, "192.0.2.1", says="reserved"), strangers_bytes=10_000, placements=100, strangers={"unknown_placements": 3, "unknown_bytes": 2000}),
        room("limits of the app: no more than half of all placements", asks(0, "a", 1, says="reserved"), asks(0, "b", 1, says="reserved"), asks(0, "c", 1, says="full"), strangers_bytes=10_000, strangers={"placements": 50, "sender_placements": 50, "unknown_placements": 50}),
        room("the bytes of a day: a stop gives none back, and a repeat takes none", asks(0, "a", 1000, "192.0.2.1", says="reserved"), asks(0, "a", 1000, "192.0.2.1", says="reserved"), stops(0, "a", says="stopped"), asks(1, "a", 1001, "192.0.2.1", says="full"), asks(1, "a", 1000, "192.0.2.1", says="reserved"), asks(2, "a", 1, "192.0.2.1", says="full"), asks(2, "a", 1, "192.0.2.2", says="reserved"), asks(3, "a", 1, "192.0.2.1", says="full", after=DAY_MS - 1), asks(3, "a", 1, "192.0.2.1", says="reserved", after=DAY_MS), strangers_bytes=10_000, placements=100, strangers={"address_placements": 9, "address_bytes_per_day": 2000}),
        room("the bytes of a day for all unknown addresses together", asks(0, "a", 2000, says="reserved"), stops(0, "a", says="stopped"), asks(1, "a", 1, says="full"), asks(1, "a", 1, "192.0.2.1", says="reserved"), asks(2, "a", 1, says="reserved", after=DAY_MS), strangers_bytes=10_000, placements=100, strangers={"unknown_bytes_per_day": 2000}),
        *(room(f"the fair share past half of the bytes, for {name}", asks(0, "a", 1000, one, says="reserved"), asks(0, "b", 1000, one, says="reserved"), asks(1, "a", 1, near, says="reserved"), asks(1, "b", 1, far, says="full"), asks(2, "a", 1, near, says="full"), asks(2, "a", 1, far, says="reserved"), asks(3, "a", 1, says="reserved"), strangers_bytes=4000, placements=100, strangers={"sender_placements": 9, "spread_when_half_full": True}) for name, one, near, far in (
            ("IPv4", "192.0.2.1", "192.0.2.200", "192.0.3.1"), ("IPv6", "2001:db8::1", "2001:db8:0:ff::1", "2001:db8:1::1"),
        )),
        room("the fair share past half of the placements", asks(0, "a", 1, says="reserved"), asks(0, "b", 1, says="reserved"), asks(1, "a", 1, "192.0.2.1", says="reserved"), asks(1, "b", 1, "192.0.2.1", says="full"), strangers_bytes=10_000, strangers={"sender_placements": 9, "spread_when_half_full": True}, placements=8),
        room("an op that this version does not know", (about("later"), None)),
        room("fields that this version does not know, and null ones", (reserve(later=[1], state=None), reserved())),
        room("malformed messages change nothing", (reserve(), reserved()), *((m, "malformed") for m in (
            *(reserve(**{field: ...}) for field in ("recipient", "upload_id", "sealed_bytes", "expires_at_ms", "permission")),
            *({k: v for k, v in about(op).items() if k != field} for op in ("reserve", "status", "stop") for field in ("hold_id", "sender")),
            reserve(sealed_bytes=0), reserve(sealed_bytes=-1), reserve(sealed_bytes="1000"), reserve(sealed_bytes=MAX_INT + 1),
            reserve(expires_at_ms=None), reserve(recipient=key_of(HR).upper()), reserve(upload_id="a b"),
            about("status") | {"hold_id": ""}, about("status") | {"sender": "any"}, about("stop") | {"hold_id": 1},
        )), (about("status"), reserved(op="status"))),
    ],
    "pickups": [
        pickup("a holder that only a permission for any lets in", (HH, present(), READY), (HH, present(), READY, 1000)),
        pickup("a holder that the permission names", (HH, present(permit=for_named), READY), live=[hold_statement(for_named)], auto=False),
        pickup("a permission for any under another route policy", (HH, present(), None), auto=False),
        pickup("the same from a holder that the person knows", (HH, present(), READY), auto=False, known=(HS, HH)),
        pickup("no live permission lets this holder in", (HH, present(), None), live=[]),
        pickup("a live permission names another holder", (HO, present(at=HO), None), live=[hold_statement(for_named)]),
        pickup("a permission that was taken back, and the same result ever after", (HH, present(), ended("withdrawn")), (HH, present(), ended("withdrawn"), 1000), (HH, present(pickup_id="again"), ended("withdrawn"), 40 * DAY_MS), live=[], known=(HS, HH)),
        pickup("taken back, and let in by another permission", (HH, present(), ended("withdrawn")), live=[hold_statement(for_named)]),
        pickup("the sender asks for the result", (HS, about("status"), answered("status", "unknown")), (HH, present(), ended("withdrawn")), (HS, about("status"), ended("withdrawn", "status"), 5000), (HO, about("status"), answered("status", "unknown")), (HH, about("status"), answered("status", "unknown")), live=[], known=(HS, HH)),
        pickup("another placement under a settled hold_id", (HH, present(), ended("withdrawn")), (HH, present(upload_id="other"), None), (HH, present(), ended("withdrawn"), 1), live=[], known=(HS, HH)),
        pickup("two senders with the same hold_id", (HH, present(), ended("withdrawn")), (HH, present(signer=HO, permit=compact(permission_body(sender=key_of(HO), seal_key=sealed["enc"]))), ended("withdrawn", sender=HO)), live=[], known=(HS, HH)),
        pickup("the deadline is over", (HH, present(), READY, DAY_MS - 1), (HH, present(), None, DAY_MS)),
        pickup("a permission signed too far ahead", (HH, present(), READY, -DAY_MS - 600_000), (HH, present(), None, -DAY_MS - 600_001)),
        pickup("a blocked holder", (HH, present(), None), blocked=(HH,)),
        pickup("a blocked sender", (HH, present(), None), blocked=(HS,), known=(HH,)),
        pickup("a placement at another holder", (HO, present(), None)),
        pickup("the name of another sender", (HH, present() | {"sender": key_of(HO)}, None)),
        pickup("another hold_id", (HH, present() | {"hold_id": "trial-02"}, None)),
        pickup("another envelope", (HH, altered, None)),
        pickup("a proof of another signer", (HH, present() | {"proof": hold_statement(bytes.fromhex(sealed["proof_signed_hex"])[len(PROOF_LABEL) :], HO, PROOF_LABEL)}, None)),
        pickup("a permission without a key for sealing", (HH, present(permit=usual_raw), None), live=[usual]),
        pickup("eight wait for their bytes", *((HH, present(f"trial-{i}"), answered("present", "ready", f"trial-{i}")) for i in range(8)), (HH, present("trial-8"), answered("present", "later", "trial-8")), (HH, present("trial-0"), answered("present", "ready", "trial-0"))),
        pickup("malformed messages change nothing", *((HH, m, "malformed") for m in (
            *(present(**{field: ...}) for field in ("pickup_id", "permission", "proof", "envelope")),
            *({k: v for k, v in present().items() if k != field} for field in ("hold_id", "sender")),
            present(pickup_id="a b"), present(proof="x"),
        )), (HH, present(), READY)),
    ],
    "upload_sealed_hex": small_bytes.hex(),
    "uploads": [
        upload("a broken upload goes on after a restart, and each answer again", (ASK, reserved()), (offered(600), kept(600)), (evidence(), has_copy("commit", "partial")), (about("status"), has_copy("status", "partial")), (ASK, has_copy("reserve", "partial")), (offered(), kept(at=600)), (evidence(), has_copy("commit", "held")), (evidence(), has_copy("commit", "held")), (about("status"), has_copy("status", "held")), (ASK, has_copy("reserve", "held"))),
        upload("the rest arrives with other bytes", (ASK, reserved()), (offered(600), kept(600)), (ASK, has_copy("reserve", "partial")), (offered(inverted=True), kept(at=600)), (evidence(), answered("commit", "denied")), (about("status"), has_copy("status", "partial"))),
        upload("evidence that does not fit, and then the right one", *WHOLE, *((evidence(**other), answered("commit", "denied")) for other in (
            {"sealed_blake3": DIGEST}, {"envelope": sealed["envelope"]}, {"proof": sealed["proof"]}, {"upload_id": "another"},
            {"proof": hold_statement(json.loads(bytes.fromhex(small_file["proof_signed_hex"])[len(PROOF_LABEL):]), HO, PROOF_LABEL)},
        )), (about("status"), has_copy("status", "partial")), (evidence(), has_copy("commit", "held"))),
        upload("other evidence after it is held changes nothing", *HELD_NOW, *((evidence(**other), answered("commit", "denied")) for other in (
            {"sealed_blake3": DIGEST}, {"envelope": sealed["envelope"]}, {"proof": sealed["proof"]}, {"upload_id": "another"},
        )), (about("status"), has_copy("status", "held"))),
        upload("a commit from another sender, and one for no placement", *WHOLE, (evidence(), answered("commit", "unknown"), 0, BY_STRANGER), (evidence(hold_id="trial-02"), answered("commit", "unknown", "trial-02")), (about("status"), has_copy("status", "partial"))),
        upload("offers that are not the reserved one", (offered(), NO_UPLOAD), *(step for other in (
            {"item": {"size": len(small_bytes) - 1}}, {"delivery_id": "another"}, {"x-peerdrop-hold": "trial-02"},
        ) for step in ((ASK, reserved()), (offered(**other), NO_UPLOAD))), (ASK, reserved()), (offered(), NO_UPLOAD, 0, BY_STRANGER), (about("status"), reserved(op="status"))),
        upload("a disk without room for the rest", (ASK, reserved()), (offered(), NO_UPLOAD, 0, {"free": len(small_bytes) - 1}), (about("status"), reserved(op="status"))),
        upload("an offer after it is held", *HELD_NOW, (ASK, has_copy("reserve", "held")), (offered(), NO_UPLOAD), (about("status"), has_copy("status", "held"))),
        upload("a stop after the commit is remembered", *HELD_NOW, (about("stop"), answered("stop", "stopped")), (evidence(), answered("commit", "stopped")), (about("status"), answered("status", "stopped"))),
        upload("a stop before the commit is not", *WHOLE, (about("stop"), answered("stop", "stopped")), (evidence(), answered("commit", "unknown")), (about("status"), answered("status", "unknown"))),
        upload("the deadline is over", *WHOLE, (about("status"), has_copy("status", "partial"), DAY_MS - 1), (evidence(), answered("commit", "unknown"), DAY_MS)),
        upload("the deadline of a held file is over", *HELD_NOW, (about("status"), has_copy("status", "held"), DAY_MS - 1), (evidence(), answered("commit", "unknown"), DAY_MS)),
        upload("on standby, and then held", *WHOLE, (evidence(standby=True), has_copy("commit", "standby")), (about("status"), has_copy("status", "standby")), (evidence(), has_copy("commit", "held")), (evidence(standby=True), has_copy("commit", "held")), needs="standby"),
    ],
}  # fmt: skip


# --- §11.12 x-rendezvous ------------------------------------------------------

PLACE = "417-829-361"
OWNER, CALLER = "01" * 32, "02" * 32
RING = [hashlib.sha256(f"peerdrop volunteer {n}".encode()).hexdigest() for n in range(1, 9)]
HINT = f"peerdrop://v2/{A}?m=push&a=1.2.3.4:4000"


def ranking(locator, bucket, keys=RING):
    def score(key):
        text = b"peerdrop/hrw/v1\0" + lp(b"public") + lp(locator.encode()) + struct.pack(">Q", bucket)
        return blake3(text + bytes.fromhex(key)).digest()

    return sorted(sorted(keys), key=score, reverse=True)


def placed(name, where, taken, locator=PLACE, now=NOW):
    """`where` gives addresses by rank, and `taken` the ranks that become places."""
    order = ranking(locator, now // 600)
    addresses = {key: where.get(rank, [f"5.6.{rank}.1"]) for rank, key in enumerate(order)}
    return {
        "name": name,
        "locator": locator,
        "now": now,
        "addresses": addresses,
        "ranking": order,
        "places": [order[rank] for rank in taken],
    }


def register(hint=HINT, owner=OWNER, seconds=600, locator=PLACE):
    return {"type": "x-rendezvous_register", "locator": locator, "hint": hint, "owner": owner, "seconds": seconds}


def lookup(caller=CALLER, locator=PLACE):
    return {"type": "x-rendezvous_lookup", "locator": locator, "caller": caller}


def release(owner=OWNER, locator=PLACE):
    return {"type": "x-rendezvous_release", "locator": locator, "owner": owner}


def held_for(seconds):
    return {"type": "x-rendezvous_held", "seconds": seconds}


def hint_for(seconds, hint=HINT):
    return {"type": "x-rendezvous_hint", "hint": hint, "seconds": seconds}


def refused_as(reason):
    return {"type": "x-rendezvous_refused", "reason": reason}


def asked_of(name, *steps):
    """What one volunteer answers. A step is seconds after its start, a message, the answer and who asks."""
    fields = ("at", "send", "answer", "from")
    return {"name": name, "steps": [dict(zip(fields, (*step, "5.6.7.8")[:4])) for step in steps]}


def hint_with(*parts, mode="m=push", peer=A):
    return f"peerdrop://v2/{peer}?" + "&".join(p for p in (mode, *parts) if p)


LATE = 1000  # seconds after a start, when a volunteer takes registrations
OTHER, OTHER_HINT = "03" * 32, hint_with("a=1.2.3.5:4000")
SOURCES = [f"5.6.{n}.1" for n in range(20)]
ACCESS, OLD_ACCESS = "04" * 32, "05" * 32


def member(message, access=ACCESS):
    return message | {"access": access}


def group_hint(name, *parts, left, policy="auto", relays=True, own=(), dns=False, looked_up=(), addresses=None, taken):
    """A hint of a directory. `left` are its relays and addresses after the policy, or none if its form is refused."""
    return {
        "name": name,
        "policy": policy,
        "relays": relays,
        "own": list(own),
        "dns": dns,
        "hint": hint_with(*parts),
        "left": left,
        "looked_up": list(looked_up),
        "addresses": addresses or {},
        "taken": taken,
    }


def group_hints():
    one, two, way = "https://one.example/", "https://two.example/", "1.2.3.4:4000"
    both = (f"r={one}", f"r={two}", f"a={way}")
    fine, home = {"one.example": ["5.6.7.8"]}, {"one.example": ["5.6.7.8", "10.0.0.5"]}
    all_left, only_way, nothing = [[one], [way]], [[], [way]], [[], []]
    private = {"policy": "private_only", "own": [one], "dns": True}
    return [
        group_hint("auto keeps a relay", *both[::2], left=all_left, looked_up=fine, addresses=fine, taken=True),
        group_hint(
            "auto, and the relay is at home", *both[::2], left=all_left, looked_up=fine, addresses=home, taken=False
        ),
        group_hint(
            "auto, and the name of the relay is not found", *both[::2], left=all_left, looked_up=fine, taken=False
        ),
        group_hint("auto in a peer without relays", *both, relays=False, left=only_way, taken=True),
        group_hint(
            "direct_only looks up no relay", *both, policy="direct_only", relays=False, left=only_way, taken=True
        ),
        group_hint(
            "direct_only, and only relays", *both[:2], policy="direct_only", relays=False, left=nothing, taken=False
        ),
        group_hint(
            "private_only keeps its own relay",
            *both,
            **private,
            left=all_left,
            looked_up=fine,
            addresses=fine,
            taken=True,
        ),
        group_hint(
            "private_only, and its own relay is at home",
            *both,
            **private,
            left=all_left,
            looked_up=fine,
            addresses=home,
            taken=False,
        ),
        group_hint("private_only, and only a relay of others", both[1], **private, left=nothing, taken=False),
        group_hint("private_only without a DNS server", *both, **private | {"dns": False}, left=only_way, taken=True),
        group_hint(
            "private_only without a relay",
            *both,
            policy="private_only",
            relays=False,
            dns=True,
            left=only_way,
            taken=True,
        ),
        group_hint(
            "a private address, whatever the policy drops",
            both[0],
            "a=192.168.1.4:4000",
            policy="direct_only",
            relays=False,
            left=None,
            taken=False,
        ),
        group_hint(
            "a relay by its address, whatever the policy drops",
            "r=https://10.0.0.5/",
            both[2],
            policy="direct_only",
            relays=False,
            left=None,
            taken=False,
        ),
    ]


FILES["rendezvous-v2.json"] = {
    "about": "Meeting by code across networks (§11.12), an experiment that is off unless a person turns it on. `codes` are texts that a person typed, with what they read as, or `code` null. `addresses` say whether an IP address is public. `rankings` give each volunteer by its key with the `addresses` behind its name (none: the name is not found), all volunteers in order for the bucket of `now`, and the `places` that a device takes. `holders` give the addresses of the places of a listener and of the `relays` in its hint, and the `order` in which it registers at the places, by their number from 0. `reached` gives the `addresses` of a name and those where a device reaches the volunteer, or none if it is passed over. `enough` says whether a listener shows a code when `held` volunteers hold the hint and its merged list has `valid` ones. `buckets` are those that a caller asks at `now`, in seconds since 1970. `hints` are links with whether a caller takes them, before it looks up a name. `requests` and `answers` are messages, well formed or malformed. `volunteer` are rows of requests to one volunteer that starts at second 0: `at` is the time, `from` the address that asks, and `answer` the message, or the status if the answer is none. `directory` is about the directory of one group: `addresses` are texts that a person entered for it, with the `host` and `port` they read as, or `host` null. `policies` say whether a peer asks `volunteers` and a directory `by_name` or `by_address`, and `dns` whether a DNS server is on its own list. `requests` go to a directory with the token `access` that holds nothing and takes registrations. `hints` are what a caller does with a hint: `relays` says whether it has relays at all, `own` are those on its own list, `left` the relays and the addresses after the policy or null if the form is refused, `looked_up` the names that it then resolves, `addresses` what these give, and `taken` whether it goes on with the hint. `rows` are like `volunteer`.",
    "codes": [
        {"typed": typed, "code": code, "locator": code and PLACE, "slot": code and 361}
        for typed, code in (
            ("417-829-361-abandon-zebra-useful", "417-829-361-abandon-zebra-useful"),
            (" 417 829  361 Abandon\tZEBRA-useful\n", "417-829-361-abandon-zebra-useful"),
            ("417-abandon-zebra-useful", None),
            ("417-829-abandon-zebra-useful", None),
            ("417-829-361-abandon-zebra", None),
            ("417-829-361-502-abandon-zebra-useful", None),
            ("417-829-361-abandon-zebra-useful-zoo", None),
            ("417-0-361-abandon-zebra-useful", None),
            ("417-829-1000-abandon-zebra-useful", None),
            ("0417-829-361-abandon-zebra-useful", None),
            ("417-829-0361-abandon-zebra-useful", None),
            ("417-829-361-abandon-zebra-peerdrop", None),
            ("abandon-417-829-361-zebra-useful", None),
            ("417-829-361-502-zebra-useful", None),
            ("417-829-\u0663\u0666\u0661-abandon-zebra-useful", None),
            ("", None),
        )
    ],
    "addresses": [
        {"address": address, "public": public}
        for public, group in (
            (
                True,
                "1.2.3.4 9.255.255.255 11.0.0.0 100.63.255.255 100.128.0.0 172.15.255.255 172.32.0.0 192.0.1.0 192.167.0.1 198.17.255.255 198.20.0.0 223.255.255.255 2000::1 2001:200::1 2606:1:2::4 3ffe::1",
            ),
            (
                False,
                "0.0.0.0 10.1.2.3 100.64.0.1 100.127.255.255 127.0.0.1 169.254.1.1 172.16.0.1 172.31.255.255 192.0.0.8 192.0.2.7 192.168.1.4 198.18.0.1 198.19.255.255 198.51.100.7 203.0.113.7 224.0.0.1 255.255.255.255 :: ::1 ::ffff:1.2.3.4 64:ff9b::102:304 fc00::1 fe80::1 ff02::1 2001::1 2001:1ff::1 2001:db8::1 2002:102:304::1 3fff::1 4000::1",
            ),
        )
        for address in group.split()
    ],
    "holders": [
        {"name": name, "places": places, "relays": relays, "order": order}
        for name, places, relays, order in (
            ("no relay in the hint", [["5.6.1.1"], ["5.6.2.1"]], [], [0, 1]),
            ("the relay is in another network", [["5.6.1.1"], ["5.6.2.1"]], ["5.6.3.1"], [0, 1]),
            ("one in the IPv4 network of the relay", [["5.6.1.1"], ["5.6.2.1"], ["5.6.3.1"]], ["5.6.1.200"], [1, 2, 0]),
            (
                "one in the IPv6 network of the relay only",
                [["5.6.1.1", "2606:1:2:3::1"], ["5.6.2.1"]],
                ["5.6.9.1", "2606:1:2:4::1"],
                [1, 0],
            ),
            (
                "two relays, and the others keep their order",
                [["5.6.1.1"], ["5.6.2.1"], ["5.6.3.1"], ["5.6.4.1"], ["5.6.5.1"]],
                ["5.6.3.9", "5.6.1.9"],
                [1, 3, 4, 0, 2],
            ),
            ("every one is in a network of a relay", [["5.6.1.1"], ["5.6.2.1"]], ["5.6.2.9", "5.6.1.9"], [0, 1]),
        )
    ],
    "reached": [
        {"name": name, "addresses": addresses, "reached": reached}
        for name, addresses, reached in (
            ("one of each family", ["5.6.9.1", "2606:1:2::1"], ["5.6.9.1", "2606:1:2::1"]),
            ("two data centres", ["5.6.40.1", "5.6.9.1"], ["5.6.9.1"]),
            ("smallest as a number, not as a text", ["5.6.100.1", "5.6.9.1"], ["5.6.9.1"]),
            ("all in the network of the smallest", ["5.6.9.7", "5.6.40.1", "5.6.9.1"], ["5.6.9.7", "5.6.9.1"]),
            ("two IPv6 networks", ["2606:1:20::1", "2606:1:3:9::1", "5.6.9.1"], ["2606:1:3:9::1", "5.6.9.1"]),
            ("one that is not public, outside what is chosen", ["5.6.9.1", "192.168.1.4"], []),
            ("an IPv4 address in the form of an IPv6 one is not public", ["5.6.9.1", "::ffff:5.6.9.2"], []),
            ("a name that is not found", [], []),
        )
    ],
    "enough": [
        {"valid": valid, "held": held, "enough": enough}
        for valid, held, enough in (
            (0, 0, False),
            (1, 0, False),
            (1, 1, True),
            (2, 1, True),
            (3, 1, False),
            (3, 2, True),
            (8, 1, False),
            (8, 3, True),
        )
    ],
    "rankings": [
        placed("eight volunteers in eight networks", {}, [0, 1, 2, 3, 4]),
        placed("another bucket", {}, [0, 1, 2, 3, 4], now=NOW + 600),
        placed("another locator", {}, [0, 1, 2, 3, 4], locator="361-829-417"),
        placed("a name that is not found", {1: []}, [0, 2, 3, 4, 5]),
        placed("a name that leads to a private address too", {0: ["5.6.9.1", "192.168.1.4"]}, [1, 2, 3, 4, 5]),
        placed("two in one IPv4 network", {0: ["5.6.9.1"], 1: ["5.6.9.200"]}, [0, 2, 3, 4, 5]),
        placed(
            "two in one IPv6 network",
            {0: ["5.6.9.1", "2606:1:2:3::1"], 2: ["2606:1:2:4::1", "5.6.10.1"]},
            [0, 1, 3, 4, 5],
        ),
        placed(
            "the network of one that was passed over is free",
            {0: ["5.6.9.1", "10.0.0.1"], 1: ["5.6.9.2"]},
            [1, 2, 3, 4, 5],
        ),
        placed("two data centres take one network", {0: ["5.6.40.1", "5.6.9.1"], 1: ["5.6.40.2"]}, [0, 1, 2, 3, 4]),
        placed(
            "one that lists the networks of others keeps out two at most",
            {
                0: ["5.6.1.9", "5.6.3.9", "5.6.4.9", "5.6.5.9", "2606:9:2::9", "2606:9:3::9"],
                2: ["5.6.2.1", "2606:9:2::1"],
                3: ["5.6.3.1", "2606:9:3::1"],
            },
            [0, 3, 4, 5, 6],
        ),
        placed("an IPv4 address in the form of an IPv6 one", {0: ["::ffff:5.6.9.1"]}, [1, 2, 3, 4, 5]),
        placed("too few are left", {n: ["10.0.0.1"] for n in range(2, 8)}, [0, 1]),
    ],
    "buckets": [
        {"now": BUCKET * 600 + second, "buckets": [BUCKET + n for n in more]}
        for BUCKET in (NOW // 600,)
        for second, more in (
            (0, (0, -1, -2)),
            (119, (0, -1, -2)),
            (120, (0, -1)),
            (479, (0, -1)),
            (480, (0, -1, 1)),
            (599, (0, -1, 1)),
        )
    ],
    "hints": [
        {"name": name, "hint": hint, "valid": valid}
        for valid, group in (
            (
                True,
                (
                    ("an address", HINT),
                    ("an IPv6 address", hint_with("a=[2606:1:2::4]:4000".replace("[", "%5B").replace("]", "%5D"))),
                    ("a relay", hint_with("r=https://relay.example/")),
                    ("a relay with a dot at its end and a port", hint_with("r=https://relay.example.:7443")),
                    (
                        "two relays and two addresses",
                        hint_with(
                            "r=https://one.example/", "r=https://two.example/", "a=1.2.3.4:4000", "a=1.2.3.5:4000"
                        ),
                    ),
                    ("512 bytes", hint_with(*["a=1.2.3.4:4000"] * 27, "a=111.112.113.114:500")),
                ),
            ),
            (
                False,
                (
                    ("more than 512 bytes", hint_with(*["a=1.2.3.4:4000"] * 27, "a=111.112.113.114:5000")),
                    ("a token", HINT + "#pdt_" + "A" * 43),
                    ("an empty fragment", HINT + "#"),
                    ("no way to the device", hint_with()),
                    ("no mode", hint_with("a=1.2.3.4:4000", mode="")),
                    ("m=pull", hint_with("a=1.2.3.4:4000", mode="m=pull")),
                    ("a name to look up", hint_with("a=1.2.3.4:4000", "h=nas.example:4000")),
                    ("an unknown parameter", hint_with("a=1.2.3.4:4000", "x-lan-tcp=1.2.3.4:4001")),
                    ("a private address beside a public one", hint_with("a=1.2.3.4:4000", "a=192.168.1.4:4000")),
                    ("a loopback address", hint_with("a=127.0.0.1:4000")),
                    ("an address of a tailnet", hint_with("a=100.101.102.103:4000")),
                    ("a link-local address", hint_with("a=169.254.1.1:4000")),
                    ("a private address in the form of IPv6", hint_with("a=%5B::ffff:192.168.1.4%5D:4000")),
                    ("a relay by its address", hint_with("r=https://1.2.3.4/")),
                    ("a relay by its IPv6 address", hint_with("r=https://%5B2606:1:2::4%5D/")),
                    (
                        "a relay by a private address in the form of IPv6",
                        hint_with("r=https://%5B::ffff:10.0.0.5%5D/"),
                    ),
                    ("a relay by an address in hexadecimal", hint_with("r=https://0x7f.1/")),
                    ("a relay by an address as one number", hint_with("r=https://2130706433/")),
                    ("a relay by an address with a dot at its end", hint_with("r=https://10.0.0.5./")),
                    ("a relay with a path", hint_with("r=https://relay.example/a")),
                    ("a relay with a port that is none", hint_with("r=https://relay.example:70000/")),
                    ("three relays", hint_with(*(f"r=https://{n}.example/" for n in ("one", "two", "three")))),
                    ("version 1", HINT.replace("//v2/", "//v1/")),
                    ("a peer id in capitals", hint_with("a=1.2.3.4:4000", peer=A.upper())),
                    ("no link", "hello"),
                ),
            ),
        )
        for name, hint in group
    ],
    "requests": {
        "valid": [
            {"name": "register", "text": compact(register()).decode()},
            {"name": "lookup", "text": compact(lookup()).decode()},
            {"name": "release", "text": compact(release()).decode()},
            {"name": "one second", "text": compact(register(seconds=1)).decode()},
            {"name": "the ends of a locator", "text": compact(lookup(locator="1-999-1")).decode()},
            {"name": "a field that this version does not know", "text": compact(lookup() | {"later": [1]}).decode()},
        ],
        "malformed": [
            {"name": name, "text": text if isinstance(text, str) else compact(text).decode()}
            for name, text in (
                ("not JSON", "<html>"),
                ("a list", [lookup()]),
                ("no type", change(lookup(), "type", ...)),
                ("another type", change(lookup(), "type", "x-rendezvous_list")),
                ("an answer", held_for(600)),
                ("no locator", change(lookup(), "locator", ...)),
                ("a locator of one number", lookup(locator="417")),
                ("a locator of two numbers", lookup(locator="417-829")),
                ("a locator of four numbers", lookup(locator="417-829-361-502")),
                ("a locator with a zero in front", lookup(locator="417-829-061")),
                ("a locator with a zero", lookup(locator="417-0-361")),
                ("a locator with 1000", lookup(locator="1000-829-361")),
                ("a whole code", lookup(locator="417-829-361-abandon-zebra-useful")),
                ("a caller in capitals", lookup(caller="AB" * 32)),
                ("a caller that is short", lookup(caller="02" * 31)),
                ("no caller", change(lookup(), "caller", None)),
                ("no owner", change(release(), "owner", ...)),
                ("an owner as a number", release(owner=1)),
                ("no hint", change(register(), "hint", ...)),
                ("an empty hint", register(hint="")),
                ("a hint that is no link", register(hint="https://example.org/")),
                ("a hint with a fragment", register(hint=HINT + "#")),
                ("a hint with a space", register(hint=HINT + " ")),
                ("a hint beyond ASCII", register(hint=HINT + "\u00e9")),
                ("a hint of 513 bytes", register(hint=HINT + "0" * (513 - len(HINT)))),
                ("no seconds", change(register(), "seconds", ...)),
                ("0 seconds", register(seconds=0)),
                ("601 seconds", register(seconds=601)),
                ("seconds with a point", compact(register()).decode().replace("600", "600.0")),
                ("a field given twice", compact(lookup()).decode()[:-1] + ',"locator":"1-1-1"}'),
            )
        ],
    },
    "answers": {
        "valid": [
            {"name": "held", "text": compact(held_for(600)).decode()},
            {"name": "released", "text": compact(held_for(0)).decode()},
            {"name": "a hint", "text": compact(hint_for(1)).decode()},
            {"name": "refused", "text": compact(refused_as("crowded")).decode()},
            {"name": "a reason that this version does not know", "text": compact(refused_as("later")).decode()},
        ],
        "malformed": [
            {"name": name, "text": text if isinstance(text, str) else compact(text).decode()}
            for name, text in (
                ("not JSON", "<html>"),
                ("a request", lookup()),
                ("held without seconds", {"type": "x-rendezvous_held"}),
                ("held for 601 seconds", held_for(601)),
                ("a hint without seconds", change(hint_for(1), "seconds", ...)),
                ("a hint that is no text", hint_for(1, hint=7)),
                ("a hint of 513 bytes", hint_for(1, hint=HINT + "0" * (513 - len(HINT)))),
                ("a reason that is no code", refused_as("Not here")),
                ("no reason", {"type": "x-rendezvous_refused"}),
                ("a field given twice", '{"type":"x-rendezvous_held","seconds":1,"seconds":2}'),
            )
        ],
    },
    "volunteer": [
        asked_of(
            "a meeting",
            (LATE, register(), held_for(600)),
            (LATE + 10, lookup(), hint_for(590)),
            (LATE + 20, release(), held_for(0)),
            (LATE + 30, lookup(), refused_as("unknown")),
        ),
        asked_of(
            "nothing is taken in the first 600 s",
            (0, register(), refused_as("busy")),
            (1, lookup(), refused_as("unknown")),
            (599, register(), refused_as("busy")),
            (600, register(), held_for(600)),
        ),
        asked_of(
            "one caller",
            (LATE, register(), held_for(600)),
            (LATE + 1, lookup(), hint_for(599)),
            (LATE + 2, lookup(OTHER), refused_as("crowded")),
            (LATE + 3, lookup(), hint_for(597)),
        ),
        asked_of(
            "a lookup before the hint is there binds nothing",
            (LATE, lookup(OTHER), refused_as("unknown")),
            (LATE + 1, register(), held_for(600)),
            (LATE + 2, lookup(), hint_for(599)),
        ),
        asked_of(
            "one owner",
            (LATE, register(), held_for(600)),
            (LATE + 1, register(OTHER_HINT, OTHER), refused_as("taken")),
            (LATE + 2, register(owner=OTHER), refused_as("taken")),
            (LATE + 3, register(OTHER_HINT), refused_as("taken")),
            (LATE + 4, release(OTHER), refused_as("unknown")),
            (LATE + 5, lookup(), hint_for(595)),
        ),
        asked_of(
            "the owner registers again",
            (LATE, register(seconds=100), held_for(100)),
            (LATE + 10, register(seconds=50), held_for(90)),
            (LATE + 20, register(seconds=600), held_for(600)),
            (LATE + 30, lookup(), hint_for(590)),
        ),
        asked_of(
            "a released locator is free again at the end of its time",
            (LATE, register(seconds=100), held_for(100)),
            (LATE + 1, release(), held_for(0)),
            (LATE + 2, register(OTHER_HINT, OTHER), refused_as("taken")),
            (LATE + 3, register(), refused_as("taken")),
            (LATE + 4, release(), refused_as("unknown")),
            (LATE + 100, register(OTHER_HINT, OTHER), held_for(600)),
        ),
        asked_of(
            "a hint ends",
            (LATE, register(seconds=100), held_for(100)),
            (LATE + 99, lookup(), hint_for(1)),
            (LATE + 100, lookup(), refused_as("unknown")),
            (LATE + 101, release(), refused_as("unknown")),
        ),
        asked_of("not a request", (LATE, held_for(1), 400), (LATE, {"type": "x-relay-list_have", "have": {}}, 400)),
        asked_of(
            "six a minute from one network",
            *((LATE, lookup(), refused_as("unknown"), f"5.6.7.{n}") for n in range(6)),
            (LATE, lookup(), refused_as("busy"), "5.6.7.200"),
            (LATE, lookup(), refused_as("unknown"), "5.6.8.1"),
            *((LATE, lookup(), refused_as("unknown"), f"2606:1:2:{n}::1") for n in range(6)),
            (LATE, lookup(), refused_as("busy"), "2606:1:2:ffff::1"),
            (LATE, lookup(), refused_as("unknown"), "2606:1:3::1"),
            (LATE + 60, lookup(), refused_as("unknown"), "5.6.7.200"),
        ),
        asked_of(
            "120 a minute in all, also from its own computer",
            *((LATE, lookup(), refused_as("unknown"), source) for source in SOURCES for _ in range(5)),
            *((LATE, lookup(), refused_as("unknown"), "127.0.0.1") for _ in range(20)),
            (LATE, lookup(), refused_as("busy"), "127.0.0.1"),
            (LATE, lookup(), refused_as("busy"), "5.6.200.1"),
            (LATE + 60, lookup(), refused_as("unknown"), "5.6.200.1"),
        ),
    ],
    "directory": {
        "access": ACCESS,
        "addresses": [
            {"address": address, "host": host, "port": port}
            for address, host, port in (
                ("https://meet.example", "meet.example", 443),
                ("https://meet.example/", "meet.example", 443),
                ("https://meet.example:7443/", "meet.example", 7443),
                ("https://nas:7443", "nas", 7443),
                ("https://192.168.1.4:7443/", "192.168.1.4", 7443),
                ("https://[fd00::4]:7443/", "fd00::4", 7443),
                ("https://[2606:1:2::4]", "2606:1:2::4", 443),
                *(
                    (address, None, None)
                    for address in (
                        "http://meet.example/",
                        "HTTPS//meet.example/",
                        "meet.example",
                        "https://",
                        "https:///",
                        "https://me@meet.example/",
                        "https://me:made-up@meet.example/",
                        "https://meet.example/group",
                        "https://meet.example//",
                        "https://meet.example?group",
                        "https://meet.example/?group",
                        "https://meet.example/#",
                        "https://meet.example#made-up",
                        "https://meet.example:0/",
                        "https://meet.example:65536/",
                        "https://meet.example:07443/",
                        "https://meet.example:+443/",
                        "https://meet.example:/",
                        "https://meet.example:7443:7443/",
                        "https://-meet.example/",
                        "https://meet..example/",
                        "https://meet_here.example/",
                        "https://me\u00e9t.example/",
                        "https://meet.example /",
                        " https://meet.example/",
                        "https://meet.example/\n",
                        "https://192.168.1/",
                        "https://192.168.1.256/",
                        "https://192.168.1.04/",
                        "https://0x7f000001/",
                        "https://2130706433/",
                        "https://fd00::4/",
                        "https://[fd00::4%25eth0]/",
                        "https://[fd00::4/",
                        "https://[192.168.1.4]/",
                        "",
                    )
                ),
            )
        ],
        "policies": [
            dict(zip(("policy", "dns", "volunteers", "by_name", "by_address"), row))
            for row in (
                ("auto", False, True, True, True),
                ("direct_only", False, True, True, True),
                ("private_only", False, False, False, True),
                ("private_only", True, False, True, True),
                ("local_only", False, False, False, False),
            )
        ],
        "requests": [
            {"name": name, "text": text if isinstance(text, str) else compact(text).decode(), "answer": answer}
            for name, text, answer in (
                ("the token", member(lookup()), refused_as("unknown")),
                ("no token", lookup(), refused_as("denied")),
                ("another token", member(lookup(), OLD_ACCESS), refused_as("denied")),
                ("null", member(lookup(), None), refused_as("denied")),
                ("a number", member(lookup(), 4), refused_as("denied")),
                ("a list with the token", member(lookup(), [ACCESS]), refused_as("denied")),
                ("63 characters", member(lookup(), ACCESS[:-1]), refused_as("denied")),
                ("65 characters", member(lookup(), ACCESS + "0"), refused_as("denied")),
                ("another token of letters, in capitals", member(lookup(), "AB" * 32), refused_as("denied")),
                ("nothing in it", member(lookup(), ""), refused_as("denied")),
                ("another name for it", lookup() | {"Access": ACCESS}, refused_as("denied")),
                ("no token, and the rest is malformed too", lookup(locator="417"), refused_as("denied")),
                ("another token and no type", {"access": OLD_ACCESS}, refused_as("denied")),
                ("the token, and no type", {"access": ACCESS}, 400),
                ("the token, and a locator of one number", member(lookup(locator="417")), 400),
                ("the token twice", compact(member(lookup())).decode()[:-1] + f',"access":"{ACCESS}"}}', 400),
                ("another token first", f'{{"access":"{OLD_ACCESS}",' + compact(member(lookup())).decode()[1:], 400),
                ("a list", [member(lookup())], 400),
                ("not JSON", "<html>", 400),
            )
        ],
        "hints": group_hints(),
        "rows": [
            asked_of(
                "a meeting",
                (LATE, member(register()), held_for(600)),
                (LATE + 10, member(lookup()), hint_for(590)),
                (LATE + 20, member(release()), held_for(0)),
                (LATE + 30, member(lookup()), refused_as("unknown")),
            ),
            asked_of(
                "somebody without the token changes nothing",
                (LATE, member(register()), held_for(600)),
                (LATE + 1, lookup(OTHER), refused_as("denied")),
                (LATE + 2, member(lookup(OTHER), OLD_ACCESS), refused_as("denied")),
                (LATE + 3, member(release(), OLD_ACCESS), refused_as("denied")),
                (LATE + 4, member(lookup()), hint_for(596)),
            ),
            asked_of(
                "one caller and one owner, also in a group",
                (LATE, member(register()), held_for(600)),
                (LATE + 1, member(lookup()), hint_for(599)),
                (LATE + 2, member(lookup(OTHER)), refused_as("crowded")),
                (LATE + 3, member(register(OTHER_HINT, OTHER)), refused_as("taken")),
            ),
            asked_of(
                "nothing is taken in the first 600 s, and a token is checked before that",
                (0, member(register()), refused_as("busy")),
                (1, member(register(), OLD_ACCESS), refused_as("denied")),
                (599, member(register()), refused_as("busy")),
                (600, member(register()), held_for(600)),
            ),
            asked_of(
                "120 requests a minute, all from one network",
                *((1020, member(lookup()), refused_as("unknown")) for _ in range(120)),
                (1021, member(lookup()), refused_as("busy")),
                (1022, lookup(), refused_as("denied")),
                (1080, member(lookup()), refused_as("unknown")),
            ),
            asked_of(
                "requests without the token use up no limit",
                *((1020, member(lookup(), OLD_ACCESS), refused_as("denied")) for _ in range(121)),
                (1021, member(lookup()), refused_as("unknown")),
            ),
        ],
    },
}


def text_of(name):
    return json.dumps(FILES[name], indent=1, ensure_ascii=True) + "\n"


if __name__ == "__main__":
    for name in FILES:
        (HERE / name).write_text(text_of(name), encoding="utf-8", newline="\n")
