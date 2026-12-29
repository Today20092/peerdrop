"""The speed comparison of CI, judged on runs recorded on a real computer (docs/benchmarks/perf/)."""

import copy
import importlib.util
import json
import os
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
spec = importlib.util.spec_from_file_location("perf", ROOT / "scripts" / "perf.py")
assert spec and spec.loader
perf = importlib.util.module_from_spec(spec)
spec.loader.exec_module(perf)

RECORDED = ROOT / "docs" / "benchmarks" / "perf"
CONTROLS = [json.loads((RECORDED / f"control-{n}.json").read_text())["runs"] for n in range(1, 5)]
SLOWDOWN = json.loads((RECORDED / "slowdown.json").read_text())
TOLERANCE = json.loads(perf.TOLERANCE.read_text())


def test_the_temporary_base_has_its_own_cargo_artifact(tmp_path):
    manifest = tmp_path / "Cargo.toml"
    for features in ("", "[features] # one already\ndefault = ['a']\na = []\n"):
        original = '[package]\nname = "peerdrop"\n' + features + '[dependencies]\nbytes = "1"\n'
        manifest.write_text(original)
        key = perf.mark_baseline(manifest)
        expected = tomllib.loads(original)
        expected.setdefault("features", {})[key] = []
        assert tomllib.loads(manifest.read_text()) == expected


def edit(*names):
    def change(repo):
        for name in names:
            (repo / name).parent.mkdir(parents=True, exist_ok=True)
            (repo / name).write_text(f"{name} changed\n")

    return change


def builds_for(
    tmp_path, monkeypatch, change, *, before=edit(), leftover=edit(), measured=CONTROLS[0], slowdown=100, exits=0
):
    """How many `ttfb` builds `perf.py` makes when the base commits `before` and the candidate commits `change`
    on top, with `leftover` uncommitted. Its runs give `measured`, and it exits with `exits`."""
    repo = tmp_path / "repo"
    for key in ("GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM"):
        monkeypatch.setenv(key, os.devnull)
    monkeypatch.delenv("GITHUB_STEP_SUMMARY", raising=False)
    files = {
        "Cargo.toml": "[workspace]\n",
        "README.md": "# r\n",
        "docs/a.md": "a\n",
        "docs/protocol/fixtures/f.json": "{}\n",
        "site/src/data/updates/1.json": "{}\n",
        "site/src/data/updates.ts": "\n",
        "crates/peerdrop/benches/ttfb.rs": "//! See `docs/ttfb.md`.\nfn main() {}\n",
        "crates/peerdrop/src/lib.rs": 'const W: &str = include_str!("v2/words.txt");\n',
        "crates/peerdrop/src/v2/words.txt": "able\n",
    }
    for name, text in files.items():
        (repo / name).parent.mkdir(parents=True, exist_ok=True)
        (repo / name).write_text(text)
    for step in (before, change):
        step(repo)
        git = ["git", "-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]
        for args in (["init", "-q"], ["add", "-A"], ["commit", "-qm", "step", "--allow-empty"]):
            subprocess.run([*git, *args], cwd=repo, check=True)
    leftover(repo)
    built = []

    def build(tree, target, into, *, baseline=False):
        built.append(baseline)
        into.touch()
        return str(into)

    waits = []
    runs = iter(measured)

    def run(program, out, slowdown=0):
        waits.append(slowdown)
        return next(runs)

    monkeypatch.setattr(perf, "ROOT", repo)
    monkeypatch.setattr(perf, "build", build)
    monkeypatch.setattr(perf, "run", run)
    argv = ["perf.py", "--base", "HEAD~1", "--out", str(repo / "out"), "--slowdown", str(slowdown)]
    monkeypatch.setattr(sys, "argv", argv)
    assert perf.main() == exits
    assert waits == [0, slowdown, 0] * (len(measured) // 3)
    return len(built)


def test_a_change_to_docs_alone_measures_one_build_as_both_sides(tmp_path, monkeypatch):
    """#89: docs-only pull requests built the same code twice, and the two builds' speeds differed."""
    docs = edit(
        "SECURITY.md",
        "docs/README.md",
        "docs/threat-model.md",
        "site/src/data/docs.ts",
        "site/src/data/updates/310.json",
    )
    assert builds_for(tmp_path / "docs", monkeypatch, docs) == 1
    assert builds_for(tmp_path / "comment", monkeypatch, edit("docs/ttfb.md")) == 1
    assert builds_for(tmp_path / "same", monkeypatch, edit()) == 1  # the same tree, as before


def test_anything_the_build_may_read_or_uncommitted_work_makes_two_builds(tmp_path, monkeypatch):
    def rename(repo):
        (repo / "crates/peerdrop/src/v2/words.txt").rename(repo / "docs/words.md")

    def reads_a_doc(repo):
        (repo / "crates/peerdrop/src/lib.rs").write_text(
            'const D: &str = include_str!(\n    "../../../docs/a.md"\n);\n'
        )

    doc = edit("docs/a.md")
    cases = {
        "benchmark": {"change": edit("crates/peerdrop/benches/ttfb.rs")},
        "source data": {"change": edit("crates/peerdrop/src/v2/words.txt")},
        "manifest": {"change": edit("Cargo.toml")},
        "lockfile": {"change": edit("Cargo.lock")},
        "fixture data": {"change": edit("docs/protocol/fixtures/f.json")},
        "site code": {"change": edit("site/src/data/updates.ts")},
        "a crate's Markdown": {"change": edit("crates/peerdrop/README.md")},
        "a rename out of the build": {"change": rename},
        "a doc the code includes": {"before": reads_a_doc, "change": doc},
        "a build script": {"before": edit("crates/peerdrop/build.rs"), "change": doc},
        "an uncommitted edit": {"change": doc, "leftover": edit("README.md")},
        "an untracked file": {"change": doc, "leftover": edit("notes.txt")},
    }
    for why, steps in cases.items():
        assert builds_for(tmp_path / why, monkeypatch, **steps) == 2, why


def test_one_build_cannot_be_slower_than_itself(tmp_path, monkeypatch):
    """#89: a slow stretch of the runner can cover the candidate's run in both measurements."""
    slow = SLOWDOWN["runs"] * 2
    doc, code = edit("docs/a.md"), edit("Cargo.toml")
    assert builds_for(tmp_path / "docs", monkeypatch, doc, measured=slow, slowdown=0) == 1
    text = (tmp_path / "docs/repo/out/report.md").read_text(encoding="utf-8")
    assert "## Transfer speed: noisy" in text and "one build served as both sides" in text
    # A real wait and a real change still fail.
    assert builds_for(tmp_path / "wait", monkeypatch, doc, measured=slow, exits=1) == 1
    assert builds_for(tmp_path / "code", monkeypatch, code, measured=slow, slowdown=0, exits=1) == 2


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


def test_a_few_late_starts_of_the_candidate_alone_are_noise_not_slower():
    # Startup µs of GitHub's runner on PR #77, which changes no product code: six of the
    # candidate's 40 starts were late, so its p95 was too, while its median was the bases'.
    seen = [
        [
            8585,
            8533,
            8644,
            8522,
            8586,
            8654,
            23528,
            8631,
            7425,
            8990,
            8791,
            8988,
            10039,
            9214,
            8394,
            8713,
            8695,
            8709,
            10669,
            8400,
        ]
        + [
            8444,
            8388,
            8490,
            8454,
            8455,
            8286,
            8275,
            8269,
            8316,
            8159,
            8276,
            8741,
            8180,
            8306,
            8178,
            8386,
            8663,
            11037,
            8342,
            8331,
        ],
        [
            8355,
            8247,
            8269,
            8154,
            8474,
            10495,
            8268,
            32115,
            17817,
            9018,
            25664,
            8292,
            9106,
            28193,
            8372,
            8432,
            11657,
            8470,
            8507,
            8639,
        ]
        + [
            8613,
            8470,
            8287,
            8421,
            8418,
            8648,
            8353,
            30428,
            24559,
            8215,
            8406,
            9814,
            8354,
            8287,
            8197,
            8327,
            8252,
            8321,
            8309,
            8379,
        ],
        [
            8294,
            8324,
            13950,
            8629,
            11104,
            8836,
            8374,
            8657,
            8354,
            8692,
            8278,
            8329,
            8368,
            8267,
            8811,
            8300,
            8427,
            11847,
            8441,
            8479,
        ]
        + [
            9419,
            8720,
            8384,
            8277,
            8476,
            8302,
            8296,
            8374,
            8219,
            8090,
            8198,
            8148,
            8331,
            8361,
            8340,
            8325,
            8806,
            8272,
            24199,
            8391,
        ],
    ]
    runs = copy.deepcopy(CONTROLS[0])
    for run, starts in zip(runs, seen):
        assert len(run["cases"]["small"]["samples"]) == len(starts)
        for sample, start in zip(run["cases"]["small"]["samples"], starts):
            sample["startup_us"] = start
    verdict, _, why = perf.judge(runs, TOLERANCE)
    assert verdict == "noisy" and any("candidate" in line for line in why), why


def test_a_slowdown_counts_only_if_a_second_measurement_shows_it_too():
    """#80 on GitHub: the candidate's whole block ran at half speed, with no change to the program."""
    slow, quiet = SLOWDOWN["runs"], CONTROLS[0]
    asked = []

    def again(runs):
        return lambda: asked.append(1) or runs

    verdict, _, why = perf.confirmed(perf.judge(slow, TOLERANCE), again(quiet), TOLERANCE)
    assert verdict == "noisy" and "measured again" in why[-1]
    assert perf.confirmed(perf.judge(slow, TOLERANCE), again(slow), TOLERANCE)[0] == "slower"
    assert perf.confirmed(perf.judge(quiet, TOLERANCE), again(slow), TOLERANCE)[0] == "quiet"
    assert len(asked) == 2  # only a slower verdict is measured again


def test_confirmation_requires_the_same_metric_and_complete_samples():
    bulk, startup = copy.deepcopy(CONTROLS[0]), copy.deepcopy(CONTROLS[0])
    for sample in bulk[1]["cases"]["bulk"]["samples"]:
        sample["bytes_per_s"] //= 4
    for sample in startup[1]["cases"]["small"]["samples"]:
        sample["startup_us"] *= 4
    first = perf.judge(bulk, TOLERANCE)
    assert first[0] == perf.judge(startup, TOLERANCE)[0] == "slower"
    assert perf.confirmed(first, lambda: startup, TOLERANCE)[0] == "noisy"
    assert perf.confirmed(first, lambda: SLOWDOWN["runs"], TOLERANCE)[0] == "slower"
    assert perf.confirmed(first, lambda: without(bulk, 1, "bulk", 0), TOLERANCE)[0] == "incomplete"


def without(runs, side, case, keep):
    """`runs` with only `keep` of one side's samples of `case`, or without the case if `keep` is None."""
    runs = copy.deepcopy(runs)
    if keep is None:
        del runs[side]["cases"][case]
    else:
        runs[side]["cases"][case]["samples"] = runs[side]["cases"][case]["samples"][:keep]
    return runs


def test_missing_empty_or_short_samples_are_incomplete_and_still_reported():
    """Ticket 6 of docs/audits/2026-12-15-peerdrop.md: an empty case raised IndexError, one sample passed as a set."""
    cases = {
        "no small case": without(CONTROLS[0], 1, "small", None),
        "0 bulk samples, not 10": without(CONTROLS[0], 0, "bulk", 0),
        "1 small samples, not 40": without(CONTROLS[0], 2, "small", 1),
        "9 bulk samples, not 10": without(CONTROLS[0], 1, "bulk", 9),
    }
    for reason, runs in cases.items():
        verdict, numbers, why = perf.judge(runs, TOLERANCE)
        assert verdict == "incomplete" and any(reason in line for line in why), (reason, why)
        text = perf.report(verdict, numbers, why, runs, "abc", 0)
        assert "## Transfer speed: incomplete" in text and reason in text
    # The workflow's warning is built from the same reasons.
    assert perf.confirmed(perf.judge(cases["no small case"], TOLERANCE), None, TOLERANCE)[0] == "incomplete"


def test_malformed_sample_rows_are_still_reported():
    for rows in (42, [None], ["bad"]):
        runs = copy.deepcopy(CONTROLS[0])
        runs[1]["cases"]["small"]["samples"] = rows
        verdict, numbers, why = perf.judge(runs, TOLERANCE)
        assert verdict == "incomplete"
        assert "## Transfer speed: incomplete" in perf.report(verdict, numbers, why, runs, "abc", 0)


def test_a_sample_without_a_usable_number_is_incomplete():
    for field, value in (
        ("startup_us", None),
        ("startup_us", 0),
        ("startup_us", "12"),
        ("startup_us", float("nan")),
        ("startup_us", True),
    ):
        runs = copy.deepcopy(CONTROLS[0])
        runs[1]["cases"]["small"]["samples"][5][field] = value
        verdict, numbers, why = perf.judge(runs, TOLERANCE)
        assert verdict == "incomplete" and "usable startup_us" in why[0], (value, why)
        assert "## Transfer speed: incomplete" in perf.report(verdict, numbers, why, runs, "abc", 0)
    runs = copy.deepcopy(CONTROLS[0])
    del runs[0]["cases"]["bulk"]["samples"][2]["bytes_per_s"]
    assert perf.judge(runs, TOLERANCE)[0] == "incomplete"
    runs = copy.deepcopy(CONTROLS[0])
    del runs[2]["cases"]
    assert "no small case" in perf.judge(runs, TOLERANCE)[2][0]


def test_a_complete_run_keeps_its_verdict_and_an_incomplete_control_cannot_calibrate():
    for runs in CONTROLS:
        assert all("incomplete" not in perf.stats(run) for run in runs)
    try:
        perf.calibrate([without(CONTROLS[0], 0, "bulk", 3)])
    except ValueError as error:
        assert "3 bulk samples, not 10" in str(error)
    else:
        raise AssertionError("calibrated on an incomplete control")
