"""The speed comparison of CI, judged on runs recorded on a real computer (docs/benchmarks/perf/)."""

import copy
import importlib.util
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
spec = importlib.util.spec_from_file_location("perf", ROOT / "scripts" / "perf.py")
perf = importlib.util.module_from_spec(spec)
spec.loader.exec_module(perf)

RECORDED = ROOT / "docs" / "benchmarks" / "perf"
CONTROLS = [json.loads((RECORDED / f"control-{n}.json").read_text())["runs"] for n in range(1, 5)]
SLOWDOWN = json.loads((RECORDED / "slowdown.json").read_text())
TOLERANCE = json.loads(perf.TOLERANCE.read_text())


def test_the_committed_tolerances_come_from_the_recorded_controls():
    assert {k: v for k, v in TOLERANCE["loopback"].items() if k != "controls"} == perf.calibrate(CONTROLS)
    assert TOLERANCE["loopback"]["controls"] == len(CONTROLS)


def test_an_unchanged_control_stays_quiet_even_when_it_did_not_set_the_tolerance():
    held_out = {"loopback": perf.calibrate(CONTROLS[:2])}
    for runs in CONTROLS[2:]:
        assert perf.judge(runs, held_out)[0] == "quiet"
    for runs in CONTROLS:
        assert perf.judge(runs, TOLERANCE)[0] == "quiet"


def test_an_injected_slowdown_alerts_with_the_raw_samples_and_how_to_run_it_again():
    assert SLOWDOWN["slowdown_ms"] == 100 and SLOWDOWN["runs"][1]["slowdown_ms"] == 100
    verdict, numbers, why = perf.judge(SLOWDOWN["runs"], TOLERANCE)
    assert verdict == "slower"
    assert any("startup" in line for line in why) and any("bytes/s" in line for line in why)

    text = perf.report(verdict, numbers, why, SLOWDOWN["runs"], SLOWDOWN["base"], 100)
    assert "## Transfer speed: slower" in text
    assert "loopback" in text and "#34" in text
    first = SLOWDOWN["runs"][1]["cases"]["small"]["samples"][0]["startup_us"]
    assert f"- candidate: startup µs [{first}," in text
    assert f"`python scripts/perf.py --base {SLOWDOWN['base']} --slowdown 100`" in text


def test_missing_samples_and_failed_trials_are_incomplete_not_slower():
    failed = copy.deepcopy(CONTROLS[0])
    failed[1]["cases"]["small"]["samples"][3]["outcome"] = "timeout"
    assert perf.judge(failed, TOLERANCE)[0] == "incomplete"
    broken = [CONTROLS[0][0], {"error": "did not build"}, CONTROLS[0][2]]
    assert perf.judge(broken, TOLERANCE)[0] == "incomplete"


def test_bases_that_disagree_are_noise_and_a_network_without_tolerances_is_not_compared():
    noisy = copy.deepcopy(CONTROLS[0])
    for sample in noisy[2]["cases"]["bulk"]["samples"]:
        sample["bytes_per_s"] //= 2
    assert perf.judge(noisy, TOLERANCE)[0] == "noisy"
    lan = copy.deepcopy(CONTROLS[0])
    for run in lan:
        run["network"] = "lan"
    verdict, _, why = perf.judge(lan, TOLERANCE)
    assert verdict == "incomplete" and "lan" in why[0]


def test_a_candidate_whose_own_samples_reach_the_base_is_noise_not_slower():
    # bytes/s of GitHub's runner on a change with no product code (PR #77): the first trials of a
    # run were half as fast as the rest.
    seen = [
        [148132069, 138165958, 151087560, 139606540, 148401990, 136274380, 137388658, 151834818, 138635772, 148577440],
        [72625025, 63604630, 63253321, 66965691, 63342039, 74494717, 132528781, 137500694, 142557331, 143733457],
        [57827842, 58774004, 54003682, 92467019, 124974140, 131567433, 136296522, 134044006, 146915325, 138001168],
    ]
    runs = copy.deepcopy(CONTROLS[0])
    for run, speeds in zip(runs, seen):
        for sample, speed in zip(run["cases"]["bulk"]["samples"], speeds):
            sample["bytes_per_s"] = speed
    verdict, _, why = perf.judge(runs, TOLERANCE)
    assert verdict == "noisy" and any("candidate" in line for line in why), why
