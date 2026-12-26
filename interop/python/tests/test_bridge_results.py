"""An offline outcome table. No mock can be a verified release or a native receipt."""

import json
from pathlib import Path

import pytest

TARGETS = json.loads(
    (Path(__file__).resolve().parents[3] / "docs/protocol/compatibility/bridges/targets.json").read_text("utf-8")
)


def sample(app, direction=0):
    pin = TARGETS["targets"][app]
    return {
        "v": 1,
        "app": app,
        "release": pin["release"],
        "revision": pin["revision"],
        "protocol": pin["protocol"],
        "direction": pin["directions"][direction],
        "path": pin["paths"][0],
        "evidence": "synthetic",
        "ack": None,
        "checksum": "absent",
        "cancelled": False,
    }


def outcome(row):
    if row["evidence"] != "synthetic" or row.get("verified") or row.get("native_receipt"):
        raise ValueError("a simulated bridge cannot attest to a peer or a native receipt")
    pin = TARGETS["targets"].get(row["app"])
    if row["v"] != TARGETS["version"] or not pin:
        return "unsupported"
    if any(row[key] != pin[key] for key in ("revision", "release", "protocol")):
        return "unsupported"
    if row["direction"] not in pin["directions"] or row["path"] not in pin["paths"]:
        return "unsupported"
    if row["checksum"] == "mismatch" or row["ack"] == 422:
        return "mismatch"
    if row["cancelled"]:
        return "cancelled"
    if row["app"] == "localsend" and row["ack"] == 200:
        return {"absent": "ack-only", "match": "checksum-checked"}.get(row["checksum"], "unresolved")
    if row["app"] == "sendme" and row["ack"] == "exported" and row["checksum"] == "match":
        return "export-checked"
    return "unresolved"


@pytest.mark.parametrize("direction", [0, 1])
def test_nullable_checksum_and_wrong_digest(direction):
    row = sample("localsend", direction) | {"ack": 200}
    assert outcome(row) == "ack-only"
    assert outcome(row | {"checksum": "match"}) == "checksum-checked"
    assert outcome(row | {"ack": 422}) == "mismatch"
    assert outcome(row | {"checksum": "mismatch"}) == "mismatch"
    assert outcome(row | {"path": "lan-http"}) == "unsupported"
    assert outcome(row | {"protocol": "localsend-v3"}) == "unsupported"


@pytest.mark.parametrize("direction", [0, 1])
def test_collection_requires_observed_export_and_byte_evidence(direction):
    row = sample("sendme", direction)
    assert outcome(row | {"ack": "served", "checksum": "match"}) == "unresolved"
    assert outcome(row | {"ack": "exported"}) == "unresolved"
    assert outcome(row | {"ack": "exported", "checksum": "match"}) == "export-checked"
    assert outcome(row | {"protocol": "/peerdrop/2"}) == "unsupported"


@pytest.mark.parametrize("app", ["localsend", "sendme"])
def test_missing_cancellation_and_unproven_claims(app):
    row = sample(app)
    assert outcome(row) == "unresolved"
    assert outcome(row | {"cancelled": True}) == "cancelled"
    assert outcome(row | {"release": "unknown"}) == "unsupported"
    assert outcome(row | {"revision": "0" * 40}) == "unsupported"
    for claim in ({"native_receipt": "saved"}, {"verified": True}, {"evidence": "upstream"}):
        with pytest.raises(ValueError):
            outcome(row | claim)
