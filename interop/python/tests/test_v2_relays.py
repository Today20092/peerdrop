"""Volunteer relays (§11.8): the vectors of relay-list-v2.json, and the schema beside them."""

import base64
import itertools
import json
from pathlib import Path

import pytest
from jsonschema import Draft202012Validator

from peerdrop_py.v2 import relays

FOLDER = Path(__file__).parents[3] / "docs/protocol/fixtures"
ALL = json.loads((FOLDER / "relay-list-v2.json").read_text("utf-8"))
SCHEMA = json.loads((FOLDER / "../schema/x-relay-list.schema.json").read_text("utf-8"))
MESSAGE = Draft202012Validator(SCHEMA)
BODY = Draft202012Validator({"$schema": SCHEMA["$schema"], "$ref": "#/$defs/body", "$defs": SCHEMA["$defs"]})
ENTRY = Draft202012Validator({"$schema": SCHEMA["$schema"], "$ref": "#/$defs/entry", "$defs": SCHEMA["$defs"]})


def named(cases):
    return [pytest.param(case, id=case["name"]) for case in cases]


def text_of(case) -> bytes:
    if "text" in case:
        return case["text"].encode()
    repeat = case["repeat"]
    return (repeat["start"] + ",".join([repeat["item"]] * repeat["count"]) + repeat["end"]).encode()


def test_the_schema_is_one():
    Draft202012Validator.check_schema(SCHEMA)
    assert bytes.fromhex(ALL["prefix_hex"]) == relays.PREFIX


@pytest.mark.parametrize("case", named(ALL["entries"]))
def test_entries(case):
    if not case["valid"]:
        with pytest.raises(relays.Invalid):
            relays.read(case["entry"], case["now"])
        return
    got = relays.read(case["entry"], case["now"])
    wanted = case["reads"]
    assert (got.key, got.url, got.signed, got.expires) == tuple(wanted[k] for k in ("key", "url", "signed", "expires"))
    assert json.loads(got.raw) == wanted
    ENTRY.validate(case["entry"])
    BODY.validate(wanted)


@pytest.mark.parametrize("case", named(ALL["entries"]))
def test_the_schema_takes_no_more_than_the_rules(case):
    """What the schema refuses is invalid. It cannot see a signature or a time, so the reverse is not so."""
    entry = case["entry"]
    if not ENTRY.is_valid(entry):
        assert not case["valid"]
        return
    try:
        body = json.loads(base64.urlsafe_b64decode(entry["body"] + "=" * (-len(entry["body"]) % 4)))
    except ValueError:
        assert not case["valid"]
        return
    if not BODY.is_valid(body):
        assert not case["valid"]


@pytest.mark.parametrize("case", named(ALL["roles"]))
def test_roles_never_make_an_entry_invalid(case):
    assert set(relays.read(case["entry"], case["now"]).roles) == set(case["roles"])


def test_a_peer_signs_what_it_reads():
    for held in ALL["keys"]:
        body = {"key": held["key"], "url": "https://relay.example/", "signed": 100, "expires": 200}
        entry = relays.sign(bytes.fromhex(held["secret_seed"]), body)
        assert relays.read(entry, 150).key == held["key"]
        with pytest.raises(relays.Invalid):
            relays.read(entry, 200)


@pytest.mark.parametrize("case", named(ALL["merges"]))
def test_merges_in_every_order(case):
    for copies in itertools.permutations(case["copies"]):
        assert relays.merge(copies, case["now"]) == case["result"]
    # Associative and idempotent: merged in two steps, and with itself.
    for cut in range(len(case["copies"]) + 1):
        first = relays.merge(case["copies"][:cut], case["now"])
        both = relays.merge([first, *case["copies"][cut:]], case["now"])
        assert both == case["result"]
        assert relays.merge([both, both], case["now"]) == both


def test_a_list_keeps_512_entries():
    signers = [bytes([n % 256, n // 256]) + bytes(30) for n in range(520)]
    entries = []
    for n, seed in enumerate(signers):
        key = relays.SigningKey(seed).verify_key.encode().hex()
        entries.append(
            relays.sign(seed, {"key": key, "url": "https://relay.example/", "signed": 1000 + n // 2, "expires": 5000})
        )
    whole = relays.merge([entries], 2000)
    assert len(whole) == relays.MAX_LIST
    read = [relays.read(e, 2000) for e in whole]
    assert [e.key for e in read] == sorted(e.key for e in read)
    assert min(e.signed for e in read) == 1004
    assert relays.merge([entries[:300], entries[200:]], 2000) == whole
    assert relays.merge([relays.merge([entries[300:]], 2000), entries[:300]], 2000) == whole


@pytest.mark.parametrize("case", named(ALL["copies"]))
def test_copies(case):
    text = text_of(case)
    if case.get("refused"):
        with pytest.raises(relays.Invalid):
            relays.copy_entries(text)
        return
    entries = relays.copy_entries(text)
    assert len(relays.merge([entries], case["now"])) == case["entries"]
    MESSAGE.validate(json.loads(text))


def test_a_copy_is_written_as_it_is_read():
    case = ALL["merges"][3]
    assert relays.copy_entries(relays.write_copy(case["result"])) == case["result"]


@pytest.mark.parametrize("case", named(ALL["differences"]))
def test_differences(case):
    now = ALL["merges"][0]["now"]
    assert relays.difference(case["held"], case["have"], now) == (case["entries"], case["want"])


@pytest.mark.parametrize("case", named(ALL["seeds"]))
def test_seeds(case):
    assert MESSAGE.is_valid(case["seed"]) == case["valid"]
    if not case["valid"]:
        with pytest.raises(relays.Invalid):
            relays.seed(case["seed"])
        return
    seed = relays.seed(case["seed"])
    assert (seed.relays_at(case["now"]) == seed.relays) == case["relays_used"]


@pytest.mark.parametrize("kind", ["valid", "malformed"])
def test_messages(kind):
    for case in ALL["messages"][kind]:
        assert MESSAGE.is_valid(case["message"]) == (kind == "valid"), case["name"]
        if kind == "valid":
            relays.message(case["message"])
        else:
            with pytest.raises(relays.Invalid):
                relays.message(case["message"])
