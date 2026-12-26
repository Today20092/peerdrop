"""Two generated runs compare only within the same environment and receipt contract."""

import json
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
EXAMPLE = ROOT / "docs/benchmarks/transfer-example.json"


@pytest.fixture
def pair():
    return json.loads(EXAMPLE.read_text("utf-8"))


def test_known_ranks_and_reproducible_output(trial_report, pair):
    result = trial_report.summarize(pair)
    assert result["comparison"] == "comparable"
    a, b = result["rows"]
    assert (a["median_us"], a["p95_us"]) == (3000, 5000)
    assert (b["median_us"], b["p95_us"]) == (6000, 10000)
    cmd = [sys.executable, "-X", "utf8", ROOT / "scripts/trial_report.py", EXAMPLE]
    assert json.loads(subprocess.check_output(cmd)) == result
    printed = subprocess.check_output([*cmd, "--table"], text=True, encoding="utf-8")
    assert printed == "\n".join(trial_report.table(result)) + "\n"
    assert printed.count("synthetic") == 2 and printed in EXAMPLE.with_name("trials.md").read_text("utf-8")


def test_failed_trials_count_and_missing_values_are_never_imputed(trial_report, pair):
    samples = pair["runs"][0]["samples"]
    samples[1] = {"outcome": "timeout"}
    del samples[2]["receipt_us"]
    samples[3] = {"outcome": "failed"}
    samples.pop()
    result = trial_report.summarize(pair)
    assert result["comparison"] == "incomplete"
    row = result["rows"][0]
    assert row["outcomes"] == {"ok": 1, "timeout": 1, "failed": 1, "missing": 2}
    assert (row["successes"], row["planned"], row["median_us"]) == (1, 5, 1000)
    samples[0]["receipt_us"] = 30000001
    row = trial_report.summarize(pair)["rows"][0]
    assert row["outcomes"]["timeout"] == 2 and row["p95_us"] is None


@pytest.mark.parametrize(
    "key,value",
    [
        ("receipt", "received"),
        ("cache", "warm"),
        ("route", "relay"),
        ("environment", "different"),
        ("source", "hardware"),
        ("storage", "memory"),
        ("direction", "b-to-a"),
        ("payload", "other"),
        ("bytes", 2000),
        ("files", 2),
        ("consent", "manual"),
        ("timeout_ms", 8000),
        ("trials", 7),
    ],
)
def test_incomparable_cases_have_no_ranking(trial_report, pair, key, value):
    other = pair["runs"][1]
    other["case"][key] = value
    if key == "cache":
        for sample in other["samples"]:
            sample.update(discovery_us=0, connection_us=0)
    report = trial_report.summarize(pair)
    assert report["comparison"] == "incomparable" and report["different"] == [key]
    assert "winner" not in report


@pytest.mark.parametrize("value", [True, -1, 0.5, "1", float("inf")])
def test_units_require_nonnegative_integer_observations(pair, trial_report, value):
    pair["runs"][0]["samples"][0]["cpu_ms"] = value
    with pytest.raises(ValueError):
        trial_report.summarize(pair)


@pytest.mark.parametrize("value", ["latest", "main", "1", "192.0.2.1", "version.secret", True])
def test_only_pinned_builds_can_be_compared(pair, trial_report, value):
    pair["runs"][0]["version"] = value
    with pytest.raises(ValueError):
        trial_report.summarize(pair)
