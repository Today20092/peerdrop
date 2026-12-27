"""Offline design examples, independent of the shipped browser and the x-webrtc upgrade."""

import json
from pathlib import Path

import pytest
from jsonschema import Draft202012Validator

STUDY = Path(__file__).resolve().parents[2] / "studies"
SCHEMA = json.loads((STUDY / "channel.schema.json").read_text("utf-8"))
VECTORS = json.loads((STUDY / "channel-cases.json").read_text("utf-8"))
Draft202012Validator.check_schema(SCHEMA)
VALIDATOR = Draft202012Validator(SCHEMA)


def outcome(trace):
    if not VALIDATOR.is_valid(trace):
        return "invalid"
    if not trace["consent"] or trace["policy"] != "auto" or trace["signal"] in {"expired", "unavailable"}:
        return "before-gather"
    if not trace["ordered"] or not trace["reliable"] or trace["association"] != "review-fixture":
        return "before-hello"

    next_id = {"open-i": 0, "open-a": 1}
    opened, pending, blocked = set(), {}, set()
    cancelled = False
    control = None
    for op, handle, *values in trace["events"]:
        if op in next_id or op == "data":
            if control is None:
                if op != "open-i":
                    return "stream-error"
                control = handle
            elif handle in opened or control not in pending:
                return "stream-error"
            if len(pending) >= 6:
                return "channel-limit"
            if op in next_id:
                if values[0] != next_id[op]:
                    return "stream-error"
                next_id[op] += 4
            opened.add(handle)
            pending[handle] = 0
        elif handle not in pending:
            return "stream-error"
        elif op == "queue":
            if not 1 <= values[0] <= 16384:
                return "message-limit"
            if handle in blocked or pending[handle] + values[0] > 65536:
                return "backpressure"
            pending[handle] += values[0]
            if pending[handle] == 65536:
                blocked.add(handle)
        elif op == "drain":
            if not 1 <= values[0] <= pending[handle]:
                return "stream-error"
            pending[handle] -= values[0]
            if pending[handle] <= 16384:
                blocked.discard(handle)
        elif op == "path-change":
            return "recheck"
        elif op == "lost":
            return "interrupted"
        elif op == "fin" and pending[handle]:
            return "stream-error"
        else:
            cancelled |= op in {"stop", "reset"}
            blocked.discard(handle)
            del pending[handle]
    if not opened or pending:
        return "interrupted"
    return "cancelled" if cancelled else "drained"


@pytest.mark.parametrize(("name", "change", "expected"), VECTORS["cases"], ids=[c[0] for c in VECTORS["cases"]])
def test_offline_channel_trace(name, change, expected):
    assert outcome(VECTORS["base"] | change) == expected, name
