"""What a recipient signs for a holder (§11.11): the vectors of hold-v2.json, and the schema beside them."""

import asyncio
import base64
import json
import sys
from pathlib import Path

import pytest
from jsonschema import Draft202012Validator

from peerdrop_py.rules import Malformed
from peerdrop_py.v2 import frames, hold, holding, messages

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "adapters"))
from python_peer import hold_pickup, hold_room  # noqa: E402

FOLDER = Path(__file__).parents[3] / "docs/protocol/fixtures"
ALL = json.loads((FOLDER / "hold-v2.json").read_text("utf-8"))
SCHEMA = json.loads((FOLDER / "../schema/x-peerdrop-hold.schema.json").read_text("utf-8"))
SEED = bytes.fromhex(ALL["keys"]["recipient"]["secret_seed"])
STATEMENT, PERMISSION, RESULT, REQUEST, REPLY = (
    Draft202012Validator({"$schema": SCHEMA["$schema"], "$ref": f"#/$defs/{name}", "$defs": SCHEMA["$defs"]})
    for name in ("statement", "permission", "result", "request", "reply")
)


def named(cases):
    return [pytest.param(case, id=case["name"]) for case in cases]


def body_of(statement):
    text = statement["body"]
    return json.loads(base64.urlsafe_b64decode(text + "=" * (-len(text) % 4)))


def test_the_schema_is_one_and_the_labels_differ():
    Draft202012Validator.check_schema(SCHEMA)
    assert bytes.fromhex(ALL["permission_label_hex"]) == hold.PERMISSION
    assert bytes.fromhex(ALL["result_label_hex"]) == hold.RESULT
    assert hold.PERMISSION != hold.RESULT


@pytest.mark.parametrize("case", named(ALL["permissions"]))
def test_permissions(case):
    if case["valid"]:
        got = hold.read_permission(case["statement"], case["recipient"])
        assert got._asdict() == {k: case["reads"].get(k) for k in got._fields}
        STATEMENT.validate(case["statement"])
        PERMISSION.validate(body_of(case["statement"]))
    else:
        with pytest.raises(hold.Invalid):
            hold.read_permission(case["statement"], case["recipient"])


@pytest.mark.parametrize("case", named(ALL["placements"]))
def test_placements(case):
    permission = hold.read_permission(case["statement"], case["recipient"])
    assert permission.allows(**case["placement"]) == case["allows"]


@pytest.mark.parametrize("case", named(ALL["results"]))
def test_results(case):
    if case["outcome"]:
        assert hold.read_result(case["statement"], **case["held"]) == case["outcome"]
        STATEMENT.validate(case["statement"])
        RESULT.validate(body_of(case["statement"]))
    else:
        with pytest.raises(hold.Invalid):
            hold.read_result(case["statement"], **case["held"])


def test_the_schema_refuses_only_what_the_rules_refuse():
    """It cannot see a signature, a repeated field or a comparison, so the reverse is not so."""
    refused = 0
    for case in ALL["permissions"]:
        try:
            fits = STATEMENT.is_valid(case["statement"]) and PERMISSION.is_valid(body_of(case["statement"]))
        except ValueError:
            continue
        refused += not fits
        assert fits or not case["valid"], case["name"]
    assert refused > 20


def test_it_signs_what_the_rust_peer_signs():
    for case in ALL["signs"]["permissions"]:
        permission = hold.Permission(**case["body"])
        assert hold.sign_permission(SEED, permission) == case["statement"]
        with pytest.raises(hold.Invalid):
            hold.sign_permission(bytes(32), permission)
        with pytest.raises(hold.Invalid):
            hold.sign_permission(SEED, permission._replace(expires_at_ms=permission.signed_ms))
    for case in ALL["signs"]["results"]:
        held = {k: v for k, v in case["body"].items() if k not in ("outcome", "signed_ms")}
        outcome, now = case["body"]["outcome"], case["body"]["signed_ms"]
        assert hold.sign_result(SEED, outcome, now, **held) == case["statement"]
        with pytest.raises(hold.Invalid):
            hold.sign_result(bytes(32), outcome, now, **held)
        with pytest.raises(hold.Invalid):
            hold.sign_result(SEED, "received", now, **held)


@pytest.mark.parametrize("case", named(ALL["conversations"]))
def test_a_sender_replies_to_each_request(case, tmp_path):
    recipient, me = ALL["keys"]["recipient"]["peer_id"], ALL["keys"]["sender"]["peer_id"]
    now = 0
    for step in case["steps"]:
        now, wanted = step["now_ms"], step["reply"]
        kept = holding.Holding(tmp_path)  # a new process each time: all it knows is on the disk
        try:
            asked = messages.decode(json.dumps(step["message"]).encode(), frames.GREETING)
            got = kept.answer(asked, me, recipient, True, now)
        except Malformed:
            got = "malformed"
        assert got == wanted
        assert REQUEST.is_valid(step["message"]) == (wanted != "malformed")
        if isinstance(wanted, dict):
            REPLY.validate(wanted)
    assert [p.permission_id for p in holding.Holding(tmp_path).usable(recipient, now)] == case["usable"]


@pytest.mark.parametrize("case", named(ALL["rooms"]))
def test_a_holder_replies_to_each_request(case, tmp_path):
    given = {k: ALL["keys"][name]["peer_id"] for k, name in (("holder", "holder"), ("known", "sender"))}
    replies = asyncio.run(hold_room(tmp_path, case | given))
    assert replies == [step["reply"] for step in case["steps"]]
    for step in case["steps"]:
        assert REQUEST.is_valid(step["message"]) == (step["reply"] != "malformed")
        if isinstance(step["reply"], dict):
            REPLY.validate(step["reply"])


@pytest.mark.parametrize("case", named(ALL["uploads"]))
def test_a_holder_takes_an_upload(case, tmp_path):
    given = {k: ALL["keys"][name]["peer_id"] for k, name in (("holder", "holder"), ("known", "sender"))}
    replies = asyncio.run(hold_room(tmp_path, case | given | {"sealed_hex": ALL["upload_sealed_hex"]}))
    assert replies == [step["reply"] for step in case["steps"]]
    for step in case["steps"]:
        if "message" in step:
            REQUEST.validate(step["message"])
            REPLY.validate(step["reply"])


@pytest.mark.parametrize("case", named(ALL["pickups"]))
def test_a_recipient_replies_to_each_request(case, tmp_path):
    replies = asyncio.run(hold_pickup(tmp_path, case | {"seed": ALL["keys"]["recipient"]["secret_seed"]}))
    assert replies == [step["reply"] for step in case["steps"]]
    for step in case["steps"]:
        assert REQUEST.is_valid(step["message"]) == (step["reply"] != "malformed")
        if isinstance(step["reply"], dict):
            REPLY.validate(step["reply"])


def test_a_field_twice_in_the_permission_is_malformed():
    twice = b'{"type":"x-peerdrop-hold","op":"allow","permission":{"body":"a","body":"a","sig":"b"}}'
    with pytest.raises(Malformed):
        messages.decode(twice, frames.GREETING)


def test_upload_frames():
    upload = Draft202012Validator({"$ref": "#/$defs/upload", "$defs": SCHEMA["$defs"]})
    for kind, cases in ALL["upload_frames"].items():
        for message in cases:
            schema = upload if message["type"] == "offer" else REPLY if "state" in message else REQUEST
            payload = json.dumps(message).encode()
            if kind == "malformed":
                assert not schema.is_valid(message)
                with pytest.raises(Malformed):
                    messages.decode(payload, frames.GREETING)
            else:
                schema.validate(message)
                assert messages.decode(payload, frames.GREETING) == message
