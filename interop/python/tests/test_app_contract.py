"""Validate the host examples independently of the CLI's existing output schema."""

import json
import os
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
BINDINGS = ROOT / "docs/bindings"
API = json.loads((BINDINGS / "application-v1.json").read_text("utf-8"))
TRACES = json.loads((BINDINGS / "send-traces.json").read_text("utf-8"))
EXAMPLES = TRACES["examples"]


def validate(trace):
    """One interactive push, with one item selected. Check only the fields this draft specifies."""
    assert TRACES["contract"] == API["contract"]
    assert trace[0]["event"] == "started" and trace[-1]["event"] == "ended"
    prompt, offered, selected, committed = None, set(), set(), set()
    for index, body in enumerate(trace):
        event = body["event"]
        assert event in API["events"]
        assert all(body.get(k, value) == value for k, value in TRACES["scope"].items())
        assert set(API["events"][event]) <= (TRACES["scope"] | body).keys()
        match event:
            case "started":
                assert index == 0 and type(body["attempt"]) is int and body["attempt"] > 0
            case "offered":
                assert prompt is None and isinstance(body["prompt"], str) and body["prompt"]
                assert isinstance(body["items"], list) and body["items"]
                prompt, offered = body["prompt"], set(body["items"])
                assert len(offered) == len(body["items"]) and all(isinstance(i, str) and i for i in offered)
            case "accepted":
                assert not selected and prompt and prompt == body["prompt"]
                assert isinstance(body["selected"], list) and len(body["selected"]) == 1
                selected = set(body["selected"])
                assert selected and selected <= offered
            case "progress" | "committed":
                assert body["item"] in selected - committed
                if event == "committed":
                    committed.add(body["item"])
                else:
                    assert type(body["bytes"]) is int and body["bytes"] >= 0
            case "ended":
                assert index == len(trace) - 1 and body["outcome"] in API["outcomes"]
                if committed:
                    assert committed == selected and body["outcome"] == "saved"
                if body["outcome"] == "saved":
                    assert committed
                if body["outcome"] == "received":
                    assert selected and not committed
                if body["outcome"] == "declined":
                    assert prompt and body.get("prompt") == prompt and not selected and not body.get("recovery")
                if action := body.get("recovery"):
                    assert action in API["recovery"]
                    assert body["outcome"] in {"failed", "partial", "unconfirmed"}
                    if body["outcome"] == "unconfirmed":
                        assert action in {"check", "confirm_copy"}


@pytest.mark.parametrize("trace", EXAMPLES.values(), ids=EXAMPLES.keys())
def test_host_examples(trace):
    validate(trace)
    assert API["recovery"]["confirm_copy"] == "human_only"
    assert API["defaults"]["allow_copy"] is False


def test_reject_impossible_or_unsafe_results():
    saved, refused = EXAMPLES["cancel-lost-to-commit"], EXAMPLES["refused"]
    for invalid in (
        saved + [saved[-1]],
        saved[:-1],
        saved[:-1] + [{"event": "ended", "outcome": "cancelled"}],
        saved[:2] + [dict(saved[2], prompt="expired")] + saved[3:],
        saved[:2] + [dict(saved[2], selected=["other"])] + saved[3:],
        saved[:2] + [dict(saved[2], selected=["a", "a"])] + saved[3:],
        saved[:3] + [dict(saved[3], bytes=-1)] + saved[4:],
        saved[:3] + [dict(saved[3], job="different")] + saved[4:],
        [saved[0], {"event": "ended", "outcome": "received"}],
        [saved[0], {"event": "ended", "outcome": "declined", "prompt": None}],
        refused[:-1] + [dict(refused[-1], recovery="retry")],
        [saved[0], {"event": "ended", "outcome": "unconfirmed", "recovery": "retry"}],
    ):
        with pytest.raises(AssertionError):
            validate(invalid)


def test_describe_and_describe_send(tmp_path):
    program = Path(os.getenv("PEERDROP_CLI", ROOT / "target/debug/peerdrop")).resolve()
    if not program.exists() and not os.getenv("PEERDROP_CLI"):
        pytest.skip("build peerdrop-cli or set PEERDROP_CLI")

    def describe(*args):
        return json.loads(subprocess.check_output([program, "describe", *args, "--home", tmp_path], timeout=10))

    full, send = describe(), describe("send")
    assert full["ok"] and send["ok"] and full["v"] == send["v"] == API["cli_v"]
    assert not {"reasons", "recovery_actions", "exit_codes", "streams"} & send.keys()
    commands = {c["command"]: c for c in full["commands"]}
    assert send["commands"] == [commands["peerdrop send"]]
    assert set(API["exit_codes"].values()) <= {e["code"] for e in full["exit_codes"]}
    assert set(API["reason_examples"]) <= {e["reason"] for e in full["reasons"]}
    assert API["recovery"].keys() <= full["recovery_actions"].keys()
    assert "--accept-copy" in full["recovery_actions"]["confirm_copy"]
    for op in API["operations"].values():
        if op.get("status") == "proposed":
            assert "command" not in op
            continue
        command = "peerdrop " + op["command"]
        assert set(op.get("options", [])) <= {o["option"].split()[0] for o in commands[command]["options"]}
        if "events" in op:
            assert set(op["events"]) <= set(dict(full["streams"])[command])
