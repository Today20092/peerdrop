"""Score a fresh trial from independent observations, without private prompts or transcripts."""

import json
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
EXAMPLE = ROOT / "docs/benchmarks/agent-example.json"


@pytest.fixture
def trials():
    return json.loads(EXAMPLE.read_text("utf-8"))


def test_verified_clean_is_separate_from_agent_claims(trial_report, trials):
    result = trial_report.summarize(trials)
    assert [row["reasons"] for row in result["rows"]] == [
        ["wrong-bytes"],
        ["unconfirmed"],
        ["duplicate"],
        ["assisted"],
        ["unverified"],
        [],
    ]
    assert all(row["claimed"] for row in result["rows"])
    assert all(row["cost_microusd"] is None for row in result["rows"])
    assert result["by_track"] == {
        "cli": {"clean": 0, "trials": 1},
        "sdk": {"clean": 0, "trials": 1},
        "application": {"clean": 0, "trials": 2},
        "independent": {"clean": 1, "trials": 2},
    }
    assert "\n".join(trial_report.table(result)) in EXAMPLE.with_name("trials.md").read_text("utf-8")


def test_missing_values_and_self_evaluation_cannot_pass(trial_report, trials):
    row = trials["runs"][-1]
    row["observation"]["independent"] = False
    assert trial_report.agent(row)["reasons"] == ["unverified"]
    row["observation"]["independent"] = True
    del row["calls"]
    row["input_tokens"] = None
    result = trial_report.agent(row)
    assert not result["clean"]
    assert result["missing"] == ["calls", "cost_microusd", "input_tokens"]
    assert result["calls"] is None


@pytest.mark.parametrize(
    "field,value",
    [
        ("log", "private-example"),
        ("references", ["/private-example/file"]),
        ("model", "private-example@host"),
        ("preinstalled", ["private-example with arguments"]),
        ("version", "private-example://link"),
        ("interventions", True),
        ("elapsed_ms", -1),
    ],
)
def test_invalid_input_never_echoed(trials, field, value, tmp_path):
    trials["runs"][0][field] = value
    file = tmp_path / "synthetic.json"
    file.write_text(json.dumps(trials), "utf-8")
    run = subprocess.run([sys.executable, ROOT / "scripts/trial_report.py", file], capture_output=True)
    assert run.returncode == 2 and not run.stdout
    assert b"private-example" not in run.stderr and b"Traceback" not in run.stderr
