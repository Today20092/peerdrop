"""A role entry cannot silently become current, independent or pairwise evidence."""

import json
from datetime import date

import kit
import pytest
import registry
from compatibility import OUT

TODAY = date(2026, 12, 26)


def test_checked_in_role_evidence_and_no_pair_claims():
    assert registry.PROGRAMS.keys() == registry.ROLES.keys()
    data = registry.directory()
    assert data["version"] == 1 and not data["pairs"] and not data["bridges"]
    roles = {r["name"]: r for r in data["roles"]}
    assert roles.keys() == registry.ROLES.keys()
    for name in ("clean-room-sender", "clean-room-receiver"):
        assert roles[name]["assessment"] == "failed"
    for name in registry.BROWSER:
        assert roles[name]["assessment"] == "partial" and roles[name]["manual_checks"] is None
    for name in ("peerdrop-py", "peerdrop-cli"):
        row = roles[name]
        assert row["reported"] == "pass" and row["manual_checks"] > 0
        assert row["assessment"] in {"historical", "manual-pending"}
    assert all(len(r["revision"]) == 40 for r in roles.values())


def test_missing_reports_stay_visible(tmp_path):
    (tmp_path / "peerdrop-cli.json").write_text("{", "utf-8")
    assert {r["assessment"] for r in registry.directory(tmp_path)["roles"]} == {"unknown"}


@pytest.fixture
def current():
    # Synthetic review case with exactly the checks of the current kit.
    report = json.loads((OUT / "peerdrop-py.json").read_text("utf-8"))
    report["kit"]["contract_blake3"] = kit.contract()
    role = report["role"]
    status = {c.id: "pass" for c in kit.selection(role, [])}
    report["checks"] = [{"test_id": c, "status": "pass", "spec_section": "§1"} for c in status]
    report["summary"] = {"pass": len(status), "fail": 0, "unsupported": 0}
    caps = set(report["peer"]["capabilities"])
    rules = [registry.matrix.judge(r, role, caps, status) for r in registry.matrix.RULES]
    report["rules"], report["by_hand"] = rules, registry.matrix.by_hand(rules, caps)
    return report


def review(report):
    return {
        "report_blake3": registry.fingerprint(report),
        "independent": True,
        "expires": "2027-01-01",
        "checked": sorted(r["id"] for r in report["by_hand"]),
    }


def test_independent_review_must_be_current_complete_and_bound_to_this_build(current):
    def judge(record):
        return registry.entry("peerdrop-py", current, kit.contract(), record, TODAY)["assessment"]

    record = review(current)
    assert judge(record) == "verified-role"
    assert judge(record | {"withdrawn": True}) == "withdrawn"
    assert judge(record | {"expires": TODAY.isoformat()}) == "expired"
    assert judge(record | {"checked": []}) == "manual-pending"
    assert judge(record | {"independent": False}) == "manual-pending"
    current["peer"]["commit"] = "0" * 40
    assert judge(record) == "manual-pending"
    current["checks"].pop()
    current["summary"]["pass"] -= 1
    assert judge(review(current)) == "incomplete"


def test_directory_never_copies_diagnostics_or_untrusted_labels(current):
    current["peer"].update(name="private-example", version="/private-example/log", adapter=["private-example"])
    current["checks"][0]["reason"] = "private-example"
    row = registry.entry("peerdrop-py", current, kit.contract(), None, TODAY)
    assert "private-example" not in json.dumps(row)


@pytest.mark.parametrize(
    "field,value", [("name", "other-implementation"), ("version", "development"), ("storage", "handed_off")]
)
def test_wrong_build_cannot_be_credited_even_with_a_review(current, field, value):
    current["peer"][field] = value
    row = registry.entry("peerdrop-py", current, kit.contract(), review(current), TODAY)
    assert row == {"name": "peerdrop-py", "assessment": "unknown"}


@pytest.mark.parametrize("field", ["version", "matrix"])
def test_earlier_kit_is_historical(current, field):
    current["kit"][field] = "0.1.0"
    row = registry.entry("peerdrop-py", current, kit.contract(), review(current), TODAY)
    assert row["assessment"] == "historical"
