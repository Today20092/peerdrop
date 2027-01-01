"""The PeerDrop v2 spec, its schema and its vectors agree with each other.

Nothing here is a v2 peer. The small readers below follow peerdrop-v2.md and share no code with
the generators, so a wrong vector or an unclear rule shows up before anybody builds on it.
"""

import importlib.util
import json
import os
import re
import struct
from pathlib import Path

import pytest
from blake3 import blake3
from jsonschema import Draft202012Validator

PROJECT = Path(__file__).resolve().parents[1]
FOLDER = Path(os.environ.get("PEERDROP_FIXTURES") or PROJECT / "../../docs/protocol/fixtures")
SPEC = (FOLDER / "../peerdrop-v2.md").read_text("utf-8")
SCHEMA = json.loads((FOLDER / "../schema/peerdrop-v2.schema.json").read_text("utf-8"))
DEFS = SCHEMA["$defs"]
UNKNOWN = 2**64 - 1


def load(name):
    return json.loads((FOLDER / f"{name}-v2.json").read_text("utf-8"))


CONTROL, DATA, BAO, LIMITS, ROUTES, MANIFESTS, TOKENS, PATHS, PRINTS = map(
    load, "control data bao limits routes manifests tokens paths fingerprints".split()
)


def cases(values):
    return pytest.mark.parametrize("case", values, ids=lambda c: c.get("name"))


def validator(name=None):
    ref = {"$ref": f"#/$defs/{name}"} if name else {k: SCHEMA[k] for k in ("type", "required", "properties", "allOf")}
    return Draft202012Validator({"$schema": SCHEMA["$schema"], **ref, "$defs": DEFS})


MESSAGE = validator()
PREVIEW = Draft202012Validator(json.loads((FOLDER / "../schema/x-preview.schema.json").read_text("utf-8")))
RELAYS = Draft202012Validator(json.loads((FOLDER / "../schema/x-relay-list.schema.json").read_text("utf-8")))
RENDEZVOUS = Draft202012Validator(json.loads((FOLDER / "../schema/x-rendezvous.schema.json").read_text("utf-8")))
HOLD = json.loads((FOLDER / "../schema/x-peerdrop-hold.schema.json").read_text("utf-8"))
HOLD = Draft202012Validator(HOLD | {"$ref": "#/$defs/message"})


def codes(name):
    """The codes a registry of the schema lists, without the form that lets later ones in."""
    node = DEFS[name]
    return set(node.get("enum") or node["anyOf"][0]["enum"])


def lp(data):
    return struct.pack(">H", len(data)) + data


# --- the files are fresh, and the schema is one ------------------------------


def test_vectors_are_fresh():
    spec = importlib.util.spec_from_file_location("generate_v2", FOLDER / "generate_v2.py")
    assert spec and spec.loader
    made = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(made)
    for name in made.FILES:
        assert (FOLDER / name).read_text("utf-8") == made.text_of(name), f"{name}: run generate_v2.py"


def test_schema_is_valid():
    Draft202012Validator.check_schema(SCHEMA)


# --- control messages --------------------------------------------------------


class Malformed(Exception):
    pass


def parse(payload: bytes):
    """§3.1 and §3.2: what comes before the schema."""

    def once(pairs):
        if len({k for k, _ in pairs}) != len(pairs):
            raise Malformed("a field given twice")
        return dict(pairs)

    def whole(text):
        raise Malformed(f"not an integer: {text}")

    def integer(text):
        value = int(text)
        if text.startswith("-") or value > 2**53 - 1:
            raise Malformed("integer outside the v2 range")
        return value

    try:
        message = json.loads(
            payload.decode("utf-8"),
            object_pairs_hook=once,
            parse_float=whole,
            parse_constant=whole,
            parse_int=integer,
        )
        json.dumps(message, ensure_ascii=False).encode("utf-8")
    except ValueError as error:
        raise Malformed(str(error)) from error
    if not isinstance(message, dict):
        raise Malformed("not an object")
    return message


def frame(case):
    data = bytes.fromhex(case["frame_hex"])
    assert struct.unpack(">I", data[:4])[0] == len(data) - 4
    return data[4:]


@cases(CONTROL["valid"])
def test_valid_messages(case):
    message = parse(frame(case))
    assert message == case["message"]
    MESSAGE.validate(message)
    assert not broken_rule(message)


@cases(CONTROL["malformed"])
def test_malformed_messages(case):
    try:
        assert not MESSAGE.is_valid(parse(frame(case)))
    except Malformed:
        assert not MESSAGE.is_valid(case["message"])


@cases(CONTROL["raw"])
def test_raw_frames(case):
    with pytest.raises(Malformed):
        parse(frame(case))


@cases(CONTROL["too_long"])
def test_length_prefix(case):
    assert struct.unpack(">I", bytes.fromhex(case["prefix_hex"]))[0] == case["allowed"] + 1


def broken_rule(message, offer=None):
    """The rules of §6 that a schema cannot state. Returns the first one broken."""
    ids = [i["id"] for i in message.get("items") or []]
    if len(set(ids)) != len(ids):
        return "two entries with one id"
    if message.get("total_pages") and message["page_index"] >= message["total_pages"]:
        return "page_index"
    if offer is None:
        return None
    offered = {i["id"]: i for i in offer["items"]}
    if not set(ids) <= set(offered):
        return "not offered"
    if message["type"] == "complete" and not message.get("total_pages") and set(ids) != set(offered):
        return "a result is missing"
    if message["type"] == "accept":
        for item in message["items"]:
            source = offered[item["id"]]
            size = source.get("size") if source["kind"] == "file" else None
            if item.get("offset") and (size is None or source.get("seekable") is False or item["offset"] > size):
                return "offset"
            if item.get("ranges") and (
                size is None or not source.get("blake3") or not ranges_fit(item["ranges"], size)
            ):
                return "ranges"
    return None


def ranges_fit(ranges, size):
    at = 0
    for start, end in ranges:
        if not at <= start < end <= groups(size):
            return False
        at = end
    return True


@cases(CONTROL["semantic"])
def test_semantic_messages(case):
    MESSAGE.validate(case["message"])
    assert broken_rule(case["message"], case.get("offer"))


def test_fields_of_other_capabilities():
    for case in CONTROL["not_negotiated"]:
        MESSAGE.validate(case["message"])
    covered = {c["capability"] for c in CONTROL["not_negotiated"] if not c["capability"].startswith("x-")}
    assert covered == codes("core_capability") - {"multi_transfer"}  # that one changes streams, not messages


def test_every_code_has_a_vector():
    seen = {}

    def note(registry, code):
        seen.setdefault(registry, set()).add(code)

    for message in (c["message"] for c in CONTROL["valid"]):
        kind = message["type"]
        note("type", kind)
        if kind in ("decline", "cancel", "pause", "refused"):
            note(f"{kind}_reason", message["reason"])
        for capability in message.get("capabilities", []):
            note("core_capability", capability)
        if kind == "hello":
            note("route_policy", message["route_policy"])
        for item in message.get("items") or []:
            if kind == "progress":
                note("phase", item["phase"])
            if "status" in item:
                note(kind, item["status"])
            if item.get("reason"):
                note("failure_reason", item["reason"])
        if kind == "delivery_status":
            note("state", message["state"])
    assert seen["type"] == set(SCHEMA["properties"]["type"]["enum"])
    for name in (
        "core_capability",
        "route_policy",
        "decline_reason",
        "cancel_reason",
        "pause_reason",
        "refused_reason",
        "failure_reason",
    ):
        assert codes(name) <= seen[name], name
    assert set(DEFS["result_item"]["properties"]["status"]["anyOf"][0]["enum"]) <= seen["complete"]
    assert "unknown" in seen["delivery_status"]
    assert {"ended", "active", "unknown"} <= seen["state"]
    assert set(DEFS["progress_item"]["properties"]["phase"]["anyOf"][0]["enum"]) <= seen["phase"]


# --- the spec text -----------------------------------------------------------


@pytest.mark.parametrize("text", re.findall(r"```json\n(.*?)```", SPEC, re.S), ids=lambda t: t[:40])
def test_spec_examples(text):
    message = parse(text.encode())
    kind = message["type"]
    apart = PREVIEW if kind.startswith("x-preview") else RELAYS if kind.startswith("x-relay") else MESSAGE
    apart = HOLD if kind == "x-peerdrop-hold" else RENDEZVOUS if kind.startswith("x-rendezvous") else apart
    apart.validate(message)
    if kind in ("x-relay-list", "x-relay-list_entries"):  # §11.8: its example is an entry of the vectors
        vectors = json.loads((FOLDER / "relay-list-v2.json").read_text("utf-8"))["entries"]
        assert all(entry in [case["entry"] for case in vectors if case["valid"]] for entry in message["entries"])


def test_spec_names_everything():
    names = {"type": SCHEMA["properties"]["type"]["enum"], "limits": DEFS["limits"]["properties"]}
    for name in DEFS:
        if name.endswith("_reason") or name in ("core_capability", "route_policy"):
            names[name] = codes(name)
    for message in DEFS.values():
        names.setdefault("field", set()).update(message.get("properties", {}))
    missing = {
        f"{group}: {n}" for group, all_ in names.items() for n in all_ if f"`{n}" not in SPEC and f'"{n}"' not in SPEC
    }
    assert not missing


def test_spec_stands_alone():
    """No link to v1, and every section it points to exists."""
    assert "peerdrop-v1" not in SPEC
    headings = set(re.findall(r"^#+ ([\d.]+?)\.? ", SPEC, re.M))
    vectors = "".join(p.read_text("utf-8") for p in FOLDER.glob("*-v2.json")) + (FOLDER / "generate_v2.py").read_text(
        "utf-8"
    )
    cited = re.findall(
        r"§(\d+(?:\.\d+)?)",
        SPEC.replace("RFC 9382 §", "").replace("RFC 8252 §", "")
        + json.dumps(SCHEMA, ensure_ascii=False)
        + vectors.replace("\\u00a7", "§"),
    )
    assert set(cited) <= headings


@pytest.mark.parametrize("name", ["x-myapp-presence", "x-app_sync-2"])
def test_app_experiment_spelling(name):
    assert validator("experimental_capability").is_valid(name)
    assert validator("capability").is_valid(name)


def check_reservations(names, retired):
    # Read the names from §11 independently. Skip §11.7, which gives an app example.
    section = SPEC.split("### 11.1 ", 1)[1].split("## 12.", 1)[0]
    section = section.split("### 11.7 ", 1)[0] + section.split("### 11.8 ", 1)[1]
    taken = set(re.findall(r'[`"](x-[a-z0-9_-]+)[`"]', section))
    assert set(names) == taken | set(retired)
    assert names == sorted(set(names))


def test_all_experiment_reservations_match_the_spec_and_schema():
    cases = load("experiments")
    assert cases["version"] == 1
    check_reservations(cases["reserved"], cases["retired"])
    assert codes("reserved_experiment") == set(cases["reserved"])
    for group in ("app", "reserved", "invalid"):
        for name in cases[group]:
            assert validator("experimental_capability").is_valid(name) == (group != "invalid"), name
            assert validator("app_experiment").is_valid(name) == (group == "app"), name


def test_a_missing_reservation_is_detected_even_after_retirement():
    record = load("experiments")
    names = record["reserved"]
    retired = record["retired"]
    with pytest.raises(AssertionError, match="x-striped"):
        check_reservations([name for name in names if name != "x-striped"], retired)
    check_reservations(sorted([*names, "x-former"]), [*retired, "x-former"])
    with pytest.raises(AssertionError, match="x-former"):
        check_reservations(names, [*retired, "x-former"])


def test_experiments_stay_out():
    assert codes("core_capability") == {
        "multi_transfer",
        "pause",
        "bao_ranges",
        "paged_manifest",
        "token",
        "fetch",
        "delivery",
    }
    names = set(SCHEMA["properties"]["type"]["enum"]).union(*(d.get("properties", {}) for d in DEFS.values()))
    gone = {
        "text",
        "resume",
        "pause_item",
        "cancel_item",
        "parallel_ranges",
        "parent_delivery_id",
        "default_status",
        "disposition",
    }
    assert not {n for n in names if n.startswith("x-")} | (names & gone)


# --- limits, routes, fingerprints --------------------------------------------


def test_limits_table():
    schema = DEFS["limits"]
    assert set(schema["properties"]) == set(LIMITS["table"])
    for name, row in LIMITS["table"].items():
        node = schema["properties"][name]
        node = node["anyOf"][0] if row["optional"] else node
        assert (node["minimum"], node["maximum"], name not in schema["required"]) == (
            row["floor"],
            row["ceiling"],
            row["optional"],
        )
        ceiling = "2^53 - 1" if row["ceiling"] == 2**53 - 1 else f"{row['ceiling']:,}"
        assert re.search(rf"\| `{name}` +\| [^|]+\| {row['floor']:,} +\| {re.escape(ceiling)} +\|", SPEC), name


@cases(LIMITS["boundaries"])
def test_limit_boundaries(case):
    assert validator("limits").is_valid(case["limits"]) == case["valid"]


def test_effective_limits():
    for case in LIMITS["effective"]:
        assert case["effective"] == min((v for v in (case["one"], case["other"]) if v is not None), default=None)


# The sixteen sessions of the table in §5.2, as control / payload: L lan, D other direct, p private relay, P public relay.
SESSIONS = {
    ("auto", "auto"): "LDpP/LDpP",
    ("auto", "direct_only"): "LDpP/LD",
    ("auto", "local_only"): "L/L",
    ("auto", "private_only"): "LDp/LDp",
    ("direct_only", "direct_only"): "LDpP/LD",
    ("direct_only", "local_only"): "L/L",
    ("direct_only", "private_only"): "LDp/LD",
    ("local_only", "local_only"): "L/L",
    ("local_only", "private_only"): "L/L",
    ("private_only", "private_only"): "LDp/LDp",
}


def test_routes():
    assert len({(c["one"], c["other"]) for c in ROUTES["pairs"]}) == len(ROUTES["pairs"]) == 16
    letters = {"lan_direct": "L", "other_direct": "D", "private_relay": "p", "public_relay": "P"}
    for case in ROUTES["pairs"]:
        wanted = SESSIONS[tuple(sorted((case["one"], case["other"])))]
        assert (
            "/".join("".join(v for k, v in letters.items() if case[on][k]) for on in ("control_on", "payload_on"))
            == wanted
        )
    assert all(f"`{a}` | `{b}`" in SPEC for a, b in SESSIONS)


@pytest.mark.parametrize("case", PRINTS["cases"], ids=lambda c: c["fingerprint"])
def test_fingerprints(case):
    data = blake3(b"peerdrop/fingerprint/v2\0" + bytes.fromhex(case["peer_id"])).digest(
        length=len(case["stream_hex"]) // 2
    )
    assert data.hex() == case["stream_hex"]
    words = [int.from_bytes(data[i : i + 4], "big") for i in range(0, len(data), 4)]
    assert [i for i, w in enumerate(words) if w >= 4_294_960_000] == case["rejected"]
    assert "-".join(str(w % 10000).zfill(4) for w in words if w < 4_294_960_000) == case["fingerprint"]
    assert case["peer_id"] not in SPEC or f"`{case['peer_id']}` | `{case['fingerprint']}`" in SPEC


# --- manifests and tokens ----------------------------------------------------


def take(offers):
    """§6.5 as a receiver: the digest, or the rule that was broken."""
    manifest = offers[0].get("manifest")
    held, bytes_, kinds, hashed = [], 0, {}, b""
    for offer in offers:
        if manifest and offer["first_item"] != len(held):
            return "a gap"
        for item in offer["items"]:
            if manifest and held and item["id"].encode() <= held[-1].encode():
                return "order"
            if manifest and item["kind"] == "file" and item.get("size") is None:
                return "unknown length"
            if item["path"] in kinds:
                return "same path"
            kinds[item["path"]] = item["kind"]
            held.append(item["id"])
            bytes_ += item.get("size") or 0
            hashed += b"".join(lp(item[k].encode()) for k in ("id", "kind", "path"))
            for number in (item.get("size"), item.get("modified_ms")):
                hashed += b"\0" if number is None else b"\1" + number.to_bytes(8, "big")
    for path in kinds:
        parts = path.split("/")
        if any(kinds.get("/".join(parts[:n])) == "file" for n in range(1, len(parts))):
            return "a file in the place of a folder"
    digest = blake3(b"peerdrop/snapshot/v2\0" + len(held).to_bytes(8, "big") + hashed).hexdigest()
    if manifest and manifest != {
        "pages": len(offers),
        "total_items": len(held),
        "total_bytes": bytes_,
        "snapshot_blake3": digest,
    }:
        return "totals"
    return digest


@cases(MANIFESTS["valid"])
def test_manifests(case):
    assert blake3(bytes.fromhex(case["hashed_hex"])).hexdigest() == case["snapshot_blake3"]
    for offers in case["offers"].values():
        for offer in offers:
            MESSAGE.validate(offer)
        assert take(offers) == case["snapshot_blake3"]


def test_manifest_fields_outside_the_digest():
    first = MANIFESTS["valid"][0]
    page = first["offers"]["3"][0]
    assert take([{**page, "items": MANIFESTS["same"]}]) == first["snapshot_blake3"]


@cases(MANIFESTS["invalid"])
def test_bad_manifests(case):
    for offer in case["offers"]:
        MESSAGE.validate(offer)
    assert len(take(case["offers"])) != 64


def mac_of(case):
    fields = [
        bytes.fromhex(case["challenge"]),
        *(case[k].encode() for k in ("issuer", "holder", "direction", "operation")),
    ]
    fields += [case["stream_id"].to_bytes(8, "big"), case["transfer_id"].encode()]
    return blake3(
        b"peerdrop/auth/v2\0" + b"".join(map(lp, fields)), key=bytes.fromhex(TOKENS["secret_hex"])
    ).hexdigest()


def test_token_proofs():
    assert all(mac_of(c) == c["mac"] for c in TOKENS["proofs"])
    assert len({c["mac"] for c in TOKENS["proofs"]}) == len(TOKENS["proofs"])
    assert all(mac_of(c) != c["mac"] for c in TOKENS["wrong"])
    assert (
        TOKENS["token_id"] == blake3(b"peerdrop/token-id/v2\0" + bytes.fromhex(TOKENS["secret_hex"])).hexdigest()[:16]
    )
    assert TOKENS["token_id"] in SPEC and TOKENS["proofs"][1]["mac"] in SPEC


def test_paths():
    safe = validator("safe_path")

    def ok(path):
        return safe.is_valid(path) and len(path.encode()) <= 1024

    assert all(map(ok, PATHS["fine"] + PATHS["refused_on_windows"]))
    assert not [p for p in PATHS["refused"] if ok(p)]


# --- data streams ------------------------------------------------------------


class ProtocolError(Exception):
    pass


def read_header(stream):
    """§7.1. Returns mode, transfer id, item id, offset, body_len and the rest."""
    at = 0

    def take(n):
        nonlocal at
        if at + n > len(stream):
            raise ProtocolError("the stream ended in the header")
        at += n
        return stream[at - n : at]

    if take(4) != b"PDD2":
        raise ProtocolError("magic")
    mode, flags = take(2)
    if mode > 1 or flags:
        raise ProtocolError("mode or flags")
    ids = []
    for _ in range(2):
        n = int.from_bytes(take(2), "big")
        if not 1 <= n <= 64:
            raise ProtocolError("id length")
        ids.append(take(n).decode("latin-1"))
        if not re.fullmatch(r"[A-Za-z0-9_-]+", ids[-1]):
            raise ProtocolError("id")
    offset, body_len = struct.unpack(">QQ", take(16))
    if body_len == UNKNOWN:
        if mode == 1 or offset:
            raise ProtocolError("unknown length")
    elif offset + body_len >= 2**53:
        raise ProtocolError("too large")
    if mode == 1 and offset % 16384:
        raise ProtocolError("alignment")
    return mode, *ids, offset, body_len, stream[at:]


@cases(DATA["cases"])
def test_whole_file_streams(case):
    mode, transfer, item, offset, body_len, rest = read_header(bytes.fromhex(case["stream_hex"]))
    assert (mode, transfer, item) == (0, DATA["transfer_id"], DATA["item_id"])
    size, whole = case["offered_size"], bytes.fromhex(case["whole_hex"])

    def result():
        if offset not in (0, case["accepted_offset"]):
            return "not_received"
        if (UNKNOWN if size is None else size - offset) != body_len:
            return "not_received"
        if size is None:
            if len(rest) < 32:
                return "not_received"
        elif len(rest) != body_len + 32:
            return "not_received"
        digest = blake3(whole[:offset] + rest[:-32]).digest()
        wanted = case["offered_blake3"]
        return "saved" if digest == rest[-32:] and wanted in (None, digest.hex()) else "hash_mismatch"

    assert result() == case["result"]


@cases(DATA["bad_headers"])
def test_bad_headers(case):
    with pytest.raises(ProtocolError):
        read_header(bytes.fromhex(case["stream_hex"]))


def test_header_layout():
    joined = b""
    for _, offset, data in DATA["layout"]:
        assert offset == len(joined)
        joined += bytes.fromhex(data)
    assert joined.hex() == DATA["header_hex"]
    assert joined.hex() in re.sub(r"\s", "", SPEC)


# --- Bao ranges: §7.4 and §7.5 from the text alone ----------------------------

IV = (0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A, 0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19)
ORDER = (2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8)
MIXES = (
    (0, 4, 8, 12),
    (1, 5, 9, 13),
    (2, 6, 10, 14),
    (3, 7, 11, 15),
    (0, 5, 10, 15),
    (1, 6, 11, 12),
    (2, 7, 8, 13),
    (3, 4, 9, 14),
)
CHUNK_START, CHUNK_END, PARENT, ROOT = 1, 2, 4, 8


def compress(cv, block, counter, length, flags):
    """The BLAKE3 compression function, for a chaining value."""
    words = list(struct.unpack("<16I", block.ljust(64, b"\0")))
    s = [*cv, *IV[:4], counter & 0xFFFFFFFF, counter >> 32, length, flags]

    def turn(x, n):
        return (x >> n | x << (32 - n)) & 0xFFFFFFFF

    for _ in range(7):
        for i, (a, b, c, d) in enumerate(MIXES):
            for word, r, q in ((words[2 * i], 16, 12), (words[2 * i + 1], 8, 7)):
                s[a] = (s[a] + s[b] + word) & 0xFFFFFFFF
                s[d] = turn(s[d] ^ s[a], r)
                s[c] = (s[c] + s[d]) & 0xFFFFFFFF
                s[b] = turn(s[b] ^ s[c], q)
        words = [words[i] for i in ORDER]
    return tuple(a ^ b for a, b in zip(s[:8], s[8:]))


def parent(pair, root):
    return struct.pack("<8I", *compress(IV, pair, 0, 64, PARENT | (ROOT if root else 0)))


def subtree(data, first_chunk, root):
    """The chaining value of up to 16 chunks."""
    if len(data) > 1024:
        left = left_len(len(data), 1024)
        return parent(
            subtree(data[:left], first_chunk, False) + subtree(data[left:], first_chunk + left // 1024, False), root
        )
    cv = IV
    blocks = [data[i : i + 64] for i in range(0, len(data), 64)] or [b""]
    for i, block in enumerate(blocks):
        flags = (CHUNK_START if i == 0 else 0) | ((CHUNK_END | (ROOT if root else 0)) if i == len(blocks) - 1 else 0)
        cv = compress(cv, block, first_chunk, len(block), flags)
    return struct.pack("<8I", *cv)


def left_len(size, unit):
    """The largest power of two times `unit` that is smaller than `size`."""
    left = unit
    while left * 2 < size:
        left *= 2
    return left


def groups(size):
    return max(1, -(-size // 16384))


def verify(payload, size, root, start, end):
    """Reads one mode 1 payload as §7.5 says. Returns the file bytes and the layout it found."""
    at, parts, out = 0, [], []

    def take(n):
        nonlocal at
        if at + n > len(payload):
            raise ValueError("the payload ends early")
        at += n
        return payload[at - n : at]

    def node(offset, length, wanted, is_root):
        if offset >= max(end * 16384, 1) or (offset + length <= start * 16384 and not is_root):
            return
        if length <= 16384:
            data = take(length)
            if subtree(data, offset // 1024, is_root) != wanted:
                raise ValueError("a chunk group does not match")
            parts.append([offset, length])
            out.append(data)
            return
        pair = take(64)
        if parent(pair, is_root) != wanted:
            raise ValueError("a hash pair does not match")
        parts.append(pair.hex())
        left = left_len(length, 16384)
        node(offset, left, pair[:32], False)
        node(offset + left, length - left, pair[32:], False)

    node(0, size, root, True)
    if at != len(payload):
        raise ValueError("bytes after the payload")
    return b"".join(out), parts


def payload_of(case):
    data = blake3(b"").digest(length=case["size"])
    return b"".join(bytes.fromhex(p) if isinstance(p, str) else data[p[0] : p[0] + p[1]] for p in case["parts"])


@cases(BAO["valid"])
def test_bao_ranges(case):
    payload, (start, end), size = payload_of(case), case["range"], case["size"]
    assert (len(payload), blake3(payload).hexdigest()) == (case["payload_len"], case["payload_blake3"])
    data = blake3(b"").digest(length=size)
    assert case["root"] == blake3(data).hexdigest()
    got, parts = verify(payload, size, bytes.fromhex(case["root"]), start, end)
    assert got == data[start * 16384 : end * 16384]
    assert parts == case["parts"]
    header = read_header(bytes.fromhex(case["header_hex"]) + payload)
    assert header == (1, BAO["transfer_id"], BAO["item_id"], case["offset"], case["body_len"], payload)
    assert (case["offset"], case["body_len"]) == (start * 16384, len(got))
    assert case["outboard_len"] == 64 * (groups(size) - 1)
    assert ranges_fit([[start, end]], size)


@cases(BAO["claims"])
def test_a_wrong_size_shows_at_the_last_group(case):
    good = next(c for c in BAO["valid"] if (c["size"], c["range"]) == (case["size"], case["range"]))
    assert case["verifies"] == (case["range"][1] < groups(case["size"]))
    try:
        verify(payload_of(good), case["claimed"], bytes.fromhex(good["root"]), *case["range"])
        assert case["verifies"]
    except ValueError:
        assert not case["verifies"]


@cases(BAO["invalid"])
def test_bad_bao_ranges(case):
    good = next(c for c in BAO["valid"] if (c["size"], c["range"]) == (case["size"], case["range"]))
    payload, change = bytearray(payload_of(good)), case["change"] or {}
    if "flip" in change:
        payload[change["flip"]] ^= 1
    if "cut" in change:
        del payload[-change["cut"] :]
    payload += bytes.fromhex(change.get("add_hex", ""))
    assert blake3(bytes(payload)).hexdigest() == case["payload_blake3"]
    with pytest.raises(ValueError):
        verify(bytes(payload), case["size"], bytes.fromhex(case["root"]), *case["range"])


def test_messages_of_the_preview_experiment():
    """§11.5 keeps its two messages apart from the schema of v2.0."""
    Draft202012Validator.check_schema(PREVIEW.schema)
    extra = PREVIEW
    preview = json.loads((FOLDER / "preview-v2.json").read_text("utf-8"))
    for case in preview["messages"]["valid"]:
        assert extra.is_valid(case["message"]), case["name"]
    for case in preview["messages"]["malformed"]:
        assert not extra.is_valid(case["message"]), case["name"]


def test_items_of_the_text_intent_experiment():
    """§11.10 keeps its field apart too."""
    extra = Draft202012Validator(json.loads((FOLDER / "../schema/x-text-intent.schema.json").read_text("utf-8")))
    hints = json.loads((FOLDER / "text-intent-v2.json").read_text("utf-8"))
    for case in hints["malformed_items"]:
        assert not extra.is_valid(case["item"]), case["name"]
    for case in hints["well_formed_items"] + hints["texts"]:
        assert extra.is_valid(case["item"]), case["name"]


def test_items_of_the_metadata_experiments():
    """§11.4 keeps its fields apart from the schema of v2.0, which an item passes too."""
    schema = json.loads((FOLDER / "../schema/x-metadata.schema.json").read_text("utf-8"))
    extra = Draft202012Validator(schema)
    metadata = json.loads((FOLDER / "metadata-v2.json").read_text("utf-8"))
    for case in metadata["malformed_items"]:
        assert not extra.is_valid(case["item"]), case["name"]
    for case in metadata["well_formed_items"]:
        assert extra.is_valid(case["item"]), case["name"]
    for case in metadata["offers"]["malformed"]:
        assert not all(extra.is_valid(item) for item in case["offer"]["items"]), case["name"]
    for case in metadata["offers"]["well_formed"]:
        assert all(extra.is_valid(item) for item in case["offer"]["items"]), case["name"]
    for case in CONTROL["not_negotiated"]:
        if case["capability"].startswith("x-"):
            assert all(extra.is_valid(item) for item in case["message"]["items"])
