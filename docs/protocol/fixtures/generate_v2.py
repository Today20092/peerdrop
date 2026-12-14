# /// script
# requires-python = ">=3.11"
# dependencies = ["blake3==1.0.8"]
# ///
"""Writes the PeerDrop v2 test vectors, the `*-v2.json` files next to this one.

It follows peerdrop-v2.md and shares no code with any implementation. Run it with
`uv run docs/protocol/fixtures/generate_v2.py`. `bao-v2.json` is the exception: the
Rust test `crates/peerdrop/tests/v2_bao.rs` writes it with the bao-tree crate.
"""

import base64
import copy
import itertools
import json
import pathlib
import struct
from urllib.parse import quote

from blake3 import blake3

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
    {"id": "1", "kind": "file", "path": "a/b.txt", "size": 5, "blake3": DIGEST, "modified_ms": 1700000000000, "mime": "text/plain"},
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
page0 = {"type": "offer", "transfer_id": ID, "delivery_id": D, "auth": auth, "manifest": manifest, "page_index": 0, "first_item": 0, "items": tree[:2]}
page1 = {"type": "offer", "transfer_id": ID, "page_index": 1, "first_item": 2, "items": tree[2:]}
paging = {"delivery_id": D, "snapshot_blake3": SNAPSHOT, "page_index": 0, "total_pages": 1}
accept = {"type": "accept", "transfer_id": ID, "items": [{"id": "1"}]}
complete = {
    "type": "complete",
    "transfer_id": ID,
    "items": [{"id": "1", "status": "saved"}, {"id": "2", "status": "skipped"}, {"id": "3", "status": "failed", "reason": "not_received"}],
}
status = {"type": "delivery_status", "delivery_id": D, "state": "ended", "items": [{"id": "1", "status": "saved"}]}
pause = {"type": "pause", "transfer_id": ID, "reason": "user_paused"}
cancel = {"type": "cancel", "transfer_id": ID, "reason": "user_cancelled"}
progress = {"type": "progress", "transfer_id": ID, "items": [{"id": "1", "phase": "transferring", "bytes_done": 4096, "bytes_verified": 0}]}
ranges = {"type": "range_request", "transfer_id": ID, "item_id": "1", "ranges": [[0, 4], [9, 10]]}
profile = {"type": "profile", "protocol": 2, "app": "example", "app_version": "1.0", "device_name": "Büro", "device_kind": "desktop", "capabilities": CORE}
nothing = {"delivery_id": None, "auth": None, "manifest": None, "page_index": None, "first_item": None}

valid = [
    ("probe", {"type": "probe"}),
    ("profile", profile),
    ("profile without labels", {"type": "profile", "protocol": 2, "capabilities": []}),
    ("the smallest hello", minimal),
    ("hello with every capability", full),
    ("hello with an experiment and an unknown capability", change(minimal, "capabilities", ["x-preview", "later"])),
    ("an unknown device kind reads as other", {**minimal, "device_kind": "fridge"}),
    ("offer", offer),
    ("offer with a token and a delivery", {**offer, "delivery_id": D, "auth": auth}),
    ("null is the same as leaving out", {**offer, **nothing, "items": [{"id": "1", "kind": "file", "path": "a", "size": None, "blake3": None}]}),
    ("an unknown item kind", {**offer, "items": [*items, {"id": "4", "kind": "later", "path": "b"}]}),
    ("a proof of the wrong form is token_invalid, not malformed", {**offer, "auth": {"token_id": "x", "mac": ""}}),
    ("a path that breaks the rules loses only that item", {**offer, "items": [*items, {"id": "4", "kind": "file", "path": "../x"}]}),
    ("unknown fields are ignored", {**offer, "later": {"a": [1]}}),
    ("the largest integer", {**offer, "items": [{"id": "1", "kind": "file", "path": "a", "size": MAX_INT}]}),
    ("the longest id", {**offer, "transfer_id": "x" * 64}),
    ("offer page 0", page0),
    ("offer page 1", page1),
    ("manifest_ack", {"type": "manifest_ack", "transfer_id": ID, "page_index": 0, "next_item": 2}),
    ("accept", accept),
    ("accept from an offset", {**accept, "items": [{"id": "1", "offset": 3, "prefix_blake3": blake3(b"hel").hexdigest()}]}),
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
        "user_declined", "unauthorized", "token_invalid", "token_expired", "token_used_up", "delivery_conflict", "manifest_invalid",
        "route_policy", "busy", "too_large", "storage_full", "unsupported", "internal", "later",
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
    ("a page without first_item", change(page1, "first_item", ...)),
    ("a manifest of no pages", change(page0, "manifest.pages", 0)),
    ("a manifest over 250000 items", change(page0, "manifest.total_items", 250001)),
    ("manifest_ack that holds nothing", {"type": "manifest_ack", "transfer_id": ID, "page_index": 0, "next_item": 0}),
    ("an accept of nothing", {**accept, "items": []}),
    ("an offset without its digest", {**accept, "items": [{"id": "1", "offset": 3}]}),
    ("an offset and ranges", {**accept, "items": [{"id": "1", "offset": 3, "prefix_blake3": DIGEST, "ranges": [[0, 1]]}]}),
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
]

text = compact(offer)
raw = [
    ("not JSON", b"{"),
    ("an empty payload", b""),
    ("not an object", b"[]"),
    ("bytes after the object", b'{"type":"probe"}x'),
    ("not UTF-8", b'{"type":"probe","later":"\xff"}'),
    ("a byte order mark", b'\xef\xbb\xbf{"type":"probe"}'),
    ("half a surrogate pair", text.replace(b"a/b.txt", b"\\ud800")),
    ("a field given twice", text.replace(b"{", b'{"transfer_id":"t",', 1)),
    ("an integer written with a fraction", text.replace(b'"size":5', b'"size":5.0')),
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
    "raw": [{"name": n, "frame_hex": frame(p)} for n, p in raw],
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
    "table": {k: {"floor": low, "ceiling": high, "optional": k in OPTIONAL_LIMITS} for k, (low, high) in LIMITS.items()},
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
            ("only what both have", ["token", "fetch", "pause"], ["pause", "token", "delivery"], ["pause", "token"], ["fetch", "delivery"]),
            ("order and repeats mean nothing", ["token", "pause", "token"], ["pause", "token"], ["pause", "token"], ["fetch"]),
            ("strings nobody knows", ["later", "token"], ["newer", "token"], ["token"], ["later", "newer"]),
            ("names are compared as they are", ["token", "Pause"], ["TOKEN", "pause", " token"], [], ["token", "pause"]),
            ("an experiment only one turned on", ["x-preview"], [], [], ["x-preview"]),
            ("a token is never dropped for a peer without it", ["token"], ["fetch"], [], ["token"]),
        )
    ],
    "labels": [
        {"name": n, "sent": sent, "show": {"app": None, "app_version": None, "device_name": None, "device_kind": None} | show}
        for n, sent, show in (
            ("none", {}, {}),
            ("all four", {k: full[k] for k in ("app", "app_version", "device_name", "device_kind")}, {"app": "example", "app_version": "1.0", "device_name": "Büro", "device_kind": "cli"}),
            ("control characters", {"app": "a\nb", "app_version": "1\u001b[2J", "device_name": "\u0000x\u007f\u0085"}, {"app": "ab", "app_version": "1[2J", "device_name": "x"}),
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
    return {"lan_direct": True, "other_direct": direct == "any", "private_relay": "private" in relays, "public_relay": "public" in relays}


pairs = []
for one, other in itertools.product(POLICIES, repeat=2):
    a, b = POLICIES[one], POLICIES[other]
    lookup, signal, payload = ([x for x in a[i] if x in b[i]] for i in (0, 1, 3))
    direct = "lan" if "lan" in (a[2], b[2]) else "any"
    pairs.append({
        "one": one,
        "other": other,
        "permissions": permissions((lookup, signal, direct, payload)),
        "control_on": paths(direct, signal),
        "payload_on": paths(direct, payload),
    })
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
    return {"peer_id": peer.hex(), "stream_hex": stream[: 4 * at].hex(), "rejected": rejected, "fingerprint": "-".join(groups)}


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
    first = {"manifest": {"pages": len(chunks), "total_items": len(entries), "total_bytes": total, "snapshot_blake3": digest, **wrong}}
    return [
        {"type": "offer", "transfer_id": ID, **({} if i else first), "page_index": i, "first_item": i * size, "items": c}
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
        {"name": n, "items": t, "hashed_hex": snapshot(t).hex(), "snapshot_blake3": blake3(snapshot(t)).hexdigest(), "offers": {str(s): pages(t, s) for s in (1, 2, 3)}}
        for n, t in (
            ("a file, a directory and an empty file", tree),
            ("ids sort as bytes: -, digits, capitals, _, small letters", [entry(i, f"p{n}") for n, i in enumerate(["-", "10", "9", "A", "_", "a"])]),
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


def case(name, whole, result, size=..., asked=0, offset=0, body_len=None, trailer=None, body=None, digest=None, more=b""):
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
    "not_tokens": ["", "pdt_", "pdt_AAECAw", "PDT_" + "A" * 43, *("pdt_" + "A" * 42 + x for x in ("AA", "B", "=", "+"))],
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
EVERY_HINT = P + A + "?m=push" + RELAY_1 + a("127.0.0.1:4000", "198.51.100.7:4000", "100.64.0.1:4000") + "&h=nas.example:4000"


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
        link(P + A + "?a=192.0.2.7:4000&a=%5B2001%3Adb8%3A%3A1%5D%3A4000", addrs=["192.0.2.7:4000", "[2001:db8::1]:4000"]),
        link(P + A + "?r=https%3A%2F%2Frelay.example%2F&h=nas.local:4000", relays=["https://relay.example/"], hosts=["nas.local:4000"]),
        link(P + A + "?later=1&later=2"),
        link(P + A + "?later&&m=pull&", mode="pull"),
        link(P + A + "?m=%70ull&r=https%3a%2f%2Frelay.example/a+b", mode="pull", relays=["https://relay.example/a+b"]),
        link(P + A + "?m=push" + RELAY_1 + RELAY_2, relays=[R1, R2]),
        link(P + A + "?h=xn--bcher-kva.example:1&h=NAS-1.local:65535", hosts=["xn--bcher-kva.example:1", "NAS-1.local:65535"]),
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
                P + A + "?m=push&r=https://" + "r" * 40 + ".example/" + a("192.0.2.7:1") + V6 + V6.replace("6666", "7777") + a("%5Bfe80::1%5D:1") + "#" + TOKEN,
                P + A + "?m=push&r=https://" + "r" * 40 + ".example/" + a("192.0.2.7:1") + a("%5Bfe80::1%5D:1") + "#" + TOKEN,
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
        "", "/a", "\\a", "a\\b", "C:/a", "C:a", "..", "../a", "a/../b", "a/..", ".", "a/./b", "a//b", "a/",
        "a\0b", "a\nb", "a\x7fb", "a\n", LONGEST + "y", "ä" * 513,
    ],
    "refused_on_windows": ["CON", "con.txt", "a/NUL", "COM1", "LPT9.log", "a.txt:x", "a.", "a ", "a/b./c", "a<b", "a|b", "a?b", "a*b", 'a"b'],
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


def text_of(name):
    return json.dumps(FILES[name], indent=1, ensure_ascii=True) + "\n"


if __name__ == "__main__":
    for name in FILES:
        (HERE / name).write_text(text_of(name), encoding="utf-8", newline="\n")
