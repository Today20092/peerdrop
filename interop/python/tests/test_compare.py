"""The comparison that CI makes between the reports of the base revision and those of a change."""

import json

import compare
from compatibility import OUT, PRIVATE
from jsonschema import Draft202012Validator
from kit import REPORT

CONTRACT = "c" * 64


def report(role="full-peer", checks=None, rules=None, commit="a" * 40, verdict=None):
    """A small report of the kit's format. `checks` and `rules`: status by id."""
    checks, rules = checks or {}, rules or {}
    made = {
        "report_version": 1,
        "verdict": verdict or ("fail" if "fail" in checks.values() else "pass" if rules else "partial"),
        "by_hand": [],
        "role": role,
        "summary": {s: sum(v == s for v in checks.values()) for s in ("pass", "fail", "unsupported")},
        "peer": {"name": "p", "version": "0", "storage": "durable", "capabilities": [], "adapter": ["python", "a.py"], "commit": commit},
        "kit": {"version": "1.1.0", "matrix": "2.0-draft.1", "contract_blake3": CONTRACT},
        "environment": {"system": "Linux", "release": "6", "machine": "x86_64", "started": "2026-12-15T00:00:00Z"},
        "tools": {"python": "3", "iroh": "1", "blake3": "1", "jsonschema": "4"},
        "recovery": {"eligible": False, "saved_survives_a_crash": "not_run", "partial_survives_a_crash": "not_run"},
        "rules": [{"id": id, "spec_section": "§1", "level": "mandatory", "status": s} for id, s in rules.items()],
        "checks": [{"test_id": id, "status": s, "spec_section": "§1"} for id, s in checks.items()],
    }  # fmt: skip
    for check in made["checks"]:
        if check["status"] == "unsupported":
            check["reason"] = "no"
        if check["status"] == "fail":
            check |= {"reason": "x", "expected": "x", "actual": "x", "next_command": "x"}
    Draft202012Validator(REPORT).validate(made)
    return made


def run(tmp_path, base, head):
    """Writes both sides as report folders and compares them as CI does. Returns the exit code, the
    evidence and the summary."""
    for side, reports in (("base", base), ("head", head)):
        (tmp_path / side).mkdir()
        for name, r in reports.items():
            (tmp_path / side / f"{name}.json").write_text(json.dumps(r), "utf-8")
    code = compare.main(
        [
            str(tmp_path / "base"),
            str(tmp_path / "head"),
            "--evidence",
            str(tmp_path / "e.json"),
            "--summary",
            str(tmp_path / "s.md"),
        ]
    )
    return code, json.loads((tmp_path / "e.json").read_text("utf-8")), (tmp_path / "s.md").read_text("utf-8")


def test_a_removed_passing_check_raises_the_alert(tmp_path):
    base = {"py": report(checks={"a.one": "pass", "a.two": "pass"})}
    head = {"py": report(checks={"a.one": "pass"})}
    code, evidence, summary = run(tmp_path, base, head)
    assert code == 1 and evidence["alert"]
    assert {"report": "py", "role": "full-peer", "check": "a.two", "base": "pass", "head": "missing"} in evidence[
        "alerts"
    ]
    assert "a.two" in summary


def test_a_new_failure_raises_the_alert(tmp_path):
    base = {"cli": report("agent-cli", checks={"a.one": "pass"}, rules={"r.one": "pass"})}
    head = {"cli": report("agent-cli", checks={"a.one": "pass", "a.new": "fail"}, rules={"r.one": "fail"})}
    code, evidence, summary = run(tmp_path, base, head)
    assert code == 1
    assert {"report": "cli", "role": "agent-cli", "check": "a.new", "base": "missing", "head": "fail"} in evidence[
        "alerts"
    ]
    assert {"report": "cli", "role": "agent-cli", "rule": "r.one", "base": "pass", "head": "fail"} in evidence["alerts"]


def test_a_missing_report_is_listed_apart_and_raises_the_alert(tmp_path):
    base = {"py": report(checks={"a.one": "pass"}), "browser-durable": report("browser-peer", checks={"a.one": "pass"})}
    head = {"py": report(checks={"a.one": "pass"}), "new": report(checks={"a.one": "pass"})}
    code, evidence, summary = run(tmp_path, base, head)
    assert code == 1
    assert evidence["missing"] == [
        {"report": "browser-durable", "role": "browser-peer", "in": "head"},
        {"report": "new", "role": "full-peer", "in": "base"},
    ]
    # One alert for the report, not one for each of its checks.
    assert evidence["alerts"] == [{"report": "browser-durable", "role": "browser-peer", "missing": "head"}]
    assert "### Missing reports" in summary


def test_a_skipped_check_is_never_a_pass_and_every_change_is_tied_to_commit_contract_and_role(tmp_path):
    base = {
        "py": report(checks={"a.one": "pass", "a.two": "unsupported"}, rules={"r.one": "pass", "r.two": "unsupported"})
    }
    head = {
        "py": report(
            checks={"a.one": "unsupported", "a.two": "pass"},
            rules={"r.one": "unsupported", "r.two": "pass"},
            commit="b" * 40,
        )
    }
    code, evidence, summary = run(tmp_path, base, head)
    assert code == 1
    assert evidence["alerts"] == [
        {"report": "py", "role": "full-peer", "rule": "r.one", "base": "pass", "head": "unsupported"},
        {"report": "py", "role": "full-peer", "check": "a.one", "base": "pass", "head": "unsupported"},
    ]
    [one] = evidence["reports"]
    assert (one["report"], one["role"]) == ("py", "full-peer")
    assert one["base"] == {"commit": "a" * 40, "contract_blake3": CONTRACT, "verdict": "pass"}
    assert one["head"] == {"commit": "b" * 40, "contract_blake3": CONTRACT, "verdict": "pass"}
    # What got better is listed too, without an alert.
    assert one["changed_rules"] == [
        {"rule": "r.one", "base": "pass", "head": "unsupported"},
        {"rule": "r.two", "base": "unsupported", "head": "pass"},
    ]
    assert {"check": "a.two", "base": "unsupported", "head": "pass"} in one["changed_checks"]
    assert "### Changed rules" in summary and "`r.two`" in summary


def test_a_rule_that_a_partial_report_did_not_observe_is_incomplete(tmp_path):
    seen = {
        "scenario.a_file_arrives": "pass",
        "scenario.stream_a_small_file": "pass",
        "scenario.a_bad_path_loses_only_that_item": "pass",
    }
    base = {"browser-durable": report("browser-peer", checks=seen)}
    head = {"browser-durable": report("browser-peer", checks=dict(list(seen.items())[:2]))}
    code, evidence, summary = run(tmp_path, base, head)
    assert code == 1
    # result.every_item has a second check that neither run made, so it is incomplete in both and
    # its passing check that went missing is the alert.
    assert evidence["reports"][0]["changed_rules"] == []
    assert evidence["alerts"] == [
        {
            "report": "browser-durable",
            "role": "browser-peer",
            "check": "scenario.a_bad_path_loses_only_that_item",
            "base": "pass",
            "head": "missing",
        }
    ]
    [one] = evidence["reports"]
    assert one["incomplete"] >= 2 and "result.saved" in one["by_hand"]
    assert "### Only a person can check" in summary and "`result.saved`" in summary


def test_the_evidence_holds_nothing_private(tmp_path):
    base = {"py": report(checks={"a.one": "pass", "a.two": "pass"})}
    head = {"py": report(checks={"a.one": "fail", "a.two": "unsupported"})}
    head["py"]["peer"]["adapter"] = ["C:/Users/alice/adapter.py", "pdt_secret"]
    head["py"]["checks"][0] |= {
        "reason": "at 203.0.113.7",
        "actual": "/home/alice/tax.pdf",
        "peer_log": "pdt_x",
        "next_command": "C:/Users/alice/kit.py",
    }
    head["py"]["checks"][1]["reason"] = "no /home/alice"
    _, evidence, summary = run(tmp_path, base, head)
    text = json.dumps(evidence).replace(CONTRACT, "") + summary.replace(CONTRACT[:12], "")
    assert not PRIVATE.search(text) and "alice" not in text


def test_the_published_reports_compare_with_themselves_without_an_alert(tmp_path):
    reports = {f.stem: json.loads(f.read_text("utf-8")) for f in OUT.glob("*.json")}
    code, evidence, _ = run(tmp_path, reports, reports)
    assert code == 0 and not evidence["missing"]
    assert {r["role"] for r in evidence["reports"]} == {
        "agent-cli",
        "full-peer",
        "minimal-sender",
        "minimal-receiver",
        "browser-peer",
    }
    assert all(r["incomplete"] for r in evidence["reports"] if r["role"] == "browser-peer")


def test_a_report_that_is_not_one_stops_the_comparison(tmp_path):
    broken = report()
    del broken["rules"]
    for side in ("base", "head"):
        (tmp_path / side).mkdir()
        (tmp_path / side / "py.json").write_text(json.dumps(broken), "utf-8")
    assert (
        compare.main(
            [
                str(tmp_path / "base"),
                str(tmp_path / "head"),
                "--evidence",
                str(tmp_path / "e"),
                "--summary",
                str(tmp_path / "s"),
            ]
        )
        == 2
    )
