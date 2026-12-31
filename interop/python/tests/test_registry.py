"""A role entry cannot silently become current, independent or pairwise evidence."""

import json
from datetime import date

import kit
import pair_matrix
import pytest
import registry
from compatibility import OUT

TODAY = date(2026, 12, 26)


def test_checked_in_role_and_pair_evidence_are_separate():
    assert registry.PROGRAMS.keys() == registry.ROLES.keys()
    data = registry.directory()
    assert data["version"] == 2
    assert [r["platform"] for r in data["pairs"]] == ["Linux", "Windows", "Windows", "Windows"]
    assert all(r["assessment"] == "historical" and len(r["cells"]) == 2 for r in data["pairs"][:2])
    released, candidate = data["pairs"][-2:]
    for sample in (released, candidate):
        assert sample["assessment"] in {"historical", "self-reported"}
        assert [c["status"] for c in sample["cells"]] == ["pass"] * 6
        assert all(b["revision"] for b in sample["builds"].values())
    assert released["builds"]["python"] == candidate["builds"]["python"]
    assert released["builds"]["rust"] != candidate["builds"]["rust"]
    assert all((OUT / r["report"]).is_file() for r in data["pairs"] + data["roles"])
    targets = json.loads((OUT / "bridges/targets.json").read_text("utf-8"))["targets"]
    assert {r["name"]: r["evidence"] for r in data["bridges"]} == {
        name: target["evidence"] for name, target in targets.items()
    }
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
    assert "\n".join(registry.table(registry.directory(tmp_path))).count("No readable report") == len(registry.ROLES)


def test_experiments_use_active_reservations_and_exclude_message_names():
    data = registry.directory()
    path = data["policies"]["reservations"]
    names = json.loads((OUT / path).read_text("utf-8"))
    experiments = {r["name"] for r in data["capabilities"] if r["status"] == "experimental"}
    assert experiments <= set(names["reserved"]) - set(names["retired"])
    assert "x-preview_request" not in experiments
    assert path in "\n".join(registry.table(data))


def test_published_dashboard_matches_the_reports():
    data = registry.directory()
    page = "\n".join(registry.table(data)) + "\n"
    assert page == (OUT / "dashboard.md").read_text("utf-8")
    assert [r["name"] for r in data["roles"]] == list(registry.ROLES)
    for record in data["roles"]:
        count = record["manual_checks"]
        assert count is None or count == len(record["manual_rules"])
        assert f"### {record['name']} {record['version']}" in page
        assert f"[`{record['assessment']}`]({record['report']})" in page
        assert record["revision"][:12] in page and record["contract_blake3"][:12] in page
    for row in data["pairs"]:
        assert row["report"] in page
    for row in data["libraries"]:
        assert row["name"] in page and (OUT / row["example"]).is_file()
    drawn = {path.name: path.read_text("utf-8") for path in (OUT / "badges").glob("*.svg")}
    assert drawn == dict(registry.badges(data)), "write them again with --badges"
    for entry in data["capabilities"]:
        assert entry["name"] in page


@pytest.fixture
def current():
    # Synthetic review case with exactly the checks of the current kit.
    report = json.loads((OUT / "peerdrop-py.json").read_text("utf-8"))
    report["environment"]["started"] = f"{TODAY.isoformat()}T00:00:00Z"
    report["kit"] = {
        "version": kit.VERSION,
        "matrix": registry.matrix.MATRIX["version"],
        "contract_blake3": kit.contract(),
    }
    role = report["role"]
    checks = kit.selection(role, [])
    status = {c.id: "pass" for c in checks}
    report["checks"] = [{"test_id": c.id, "status": "pass", "spec_section": c.section} for c in checks]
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
    current["by_hand"][0]["id"] = "private-example"
    row = registry.entry("peerdrop-py", current, kit.contract(), None, TODAY)
    assert "private-example" not in json.dumps(row)
    assert row["assessment"] == "incomplete"
    current["environment"]["started"] = "private-example"
    assert registry.entry("peerdrop-py", current, kit.contract(), review(current), TODAY)["assessment"] == "unknown"
    current["peer"].update(name="private-example", version="/private-example/log", adapter=["private-example"])
    current["checks"][0]["reason"] = "private-example"
    row = registry.entry("peerdrop-py", current, kit.contract(), None, TODAY)
    assert "private-example" not in json.dumps(row)


def test_an_unrelated_spec_section_cannot_certify_the_test(current):
    current["checks"][0]["spec_section"] = "§999"
    row = registry.entry("peerdrop-py", current, kit.contract(), review(current), TODAY)
    assert row["assessment"] == "incomplete"


@pytest.mark.parametrize("field,value", [("eligible", False), ("partial_survives_a_crash", "fail")])
def test_recovery_claim_must_match_checks_before_certification(current, field, value):
    current["recovery"][field] = value
    row = registry.entry("peerdrop-py", current, kit.contract(), review(current), TODAY)
    assert row["assessment"] == "incomplete"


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


def test_search_scopes_both_formats_to_public_records():
    data = registry.directory(search="HaNdEd_OfF")
    assert [r["name"] for r in data["roles"]] == ["browser-handed_off"]
    assert len(data["pairs"]) == 2
    assert all(r["outside_focus"]["browser-handed_off"] == "untested" for r in data["pairs"])
    assert not data["bridges"]
    assert "[browser-durable]" not in "\n".join(registry.table(data))
    matches = registry.directory(search="x-short-code")["capabilities"]
    assert matches[0]["status"] == "experimental"
    assert {r["name"] for r in registry.directory()["capabilities"] if r["status"] == "stable"} == set(
        pair_matrix.capability.REGISTRY
    )
    assert registry.directory(search="1.19.1")["bridges"][0]["name"] == "localsend"


def test_review_ingestion_does_not_expose_report_or_reviewer_text(current, tmp_path):
    current["environment"]["system"] = "private-example"
    current["peer"]["experiments"] = ["x-preview", "private-example"]
    current["peer"]["adapter"] = ["private-example"]
    (tmp_path / "peerdrop-py.json").write_text(json.dumps(current))
    record = review(current) | {"withdrawn": True, "notes": "private-example"}
    data = registry.directory(tmp_path, reviews={registry.fingerprint(current): record}, today=TODAY)
    assert "private-example" not in json.dumps(data)
    assert "withdrawn" in "\n".join(registry.table(data))


def test_only_a_reviewed_current_result_has_a_green_badge(current):
    def color(assessment):
        return registry.badge("peerdrop-py", "0.1.0", assessment, "2026-12-26").split('fill="')[2][:7]

    row = registry.entry("peerdrop-py", current, kit.contract(), review(current), TODAY)
    green = color(row["assessment"])
    assert row["assessment"] == "verified-role" and green == color("reproduced-pair")
    others = (
        "failed partial incomplete historical manual-pending automated-only self-reported expired withdrawn unknown"
    )
    assert all(color(label) != green for label in others.split())


@pytest.fixture
def pair():
    report = registry.read(OUT / "../../audits/2026-12-26-pair-windows.json")
    report.update(
        pair_matrix.CONTEXT,
        tested=TODAY.isoformat(),
        outside_focus=pair_matrix.COVERAGE,
        contract_blake3=kit.contract(),
    )
    for build in report["builds"].values():
        build["version"] = "0.1.0"
    report["cells"] = []
    for job, (_, case) in pair_matrix.JOBS.items():
        cell = pair_matrix.identity(job, 2) | {"status": "pass", "negotiated": ["multi_transfer"]}
        if case in ("cancel", "refuse"):
            cell.update(inbox_empty=True, outcome="cancelled" if case == "cancel" else "user_declined")
        else:
            cell.update(saved_receipt=True, bytes_match=True)
        report["cells"].append(cell)
    return report


def test_older_pair_scope_keeps_the_build_in_history(pair):
    older = pair | {"kit": "0.9.0"}
    subset = pair | {"outside_focus": {"browser-durable": "untested"}}
    for past in (older, subset):
        entry = registry.pair_entry(past, kit.contract(), None, TODAY)
        assert entry["assessment"] == "historical"
        assert entry["builds"] == pair["builds"]
        assert not pair_matrix.passed(past, kit.contract())
        assert not pair_matrix.compare(past, pair)["comparable"]
    unknown = pair | {"outside_focus": {"personal": "not for release"}}
    assert "personal" not in json.dumps(registry.pair_entry(unknown, kit.contract(), None, TODAY))


def test_results_from_tomorrow_cannot_earn_a_badge(current, pair):
    current["environment"]["started"] = "2026-12-27T00:00:00Z"
    pair["tested"] = "2026-12-27"
    role = registry.entry("peerdrop-py", current, kit.contract(), review(current), TODAY)
    assert role["assessment"] == "unknown"
    assert registry.pair_entry(pair, kit.contract(), None, TODAY)["assessment"] == "unknown"


def test_pair_review_requires_exact_current_observations_and_both_builds(pair, tmp_path):
    path = tmp_path / "private-example.json"

    def judge(**changes):
        path.write_text(json.dumps(pair))
        digest = registry.fingerprint(pair)
        record = {
            "report_blake3": digest,
            "independent": True,
            "expires": "2027-01-01",
            "checked": sorted(pair_matrix.JOBS),
        } | changes
        data = registry.directory(tmp_path, pairs=[path], reviews={digest: record}, today=TODAY)
        assert "private-example" not in json.dumps(data)
        (row,) = data["pairs"]
        assert row["assessment"] in "\n".join(registry.table(data))
        return row["assessment"]

    assert judge() == "reproduced-pair"
    assert judge(independent=False) == "self-reported"
    assert judge(report_blake3="0" * 64) == "self-reported"
    assert judge(checked=[]) == "self-reported"
    assert judge(withdrawn=True) == "withdrawn"
    assert judge(expires=TODAY.isoformat()) == "expired"
    pair["builds"]["rust"]["revision"] = None
    assert judge() == "self-reported"
    pair["cells"][0]["negotiated"].append("private-example")
    assert judge() == "incomplete"
    pair["verdict"] = "partial"
    assert judge() == "partial"
    pair["verdict"] = "fail"
    assert judge() == "failed"
    pair["os"] = "private-example"
    assert judge() == "unknown"


def test_local_program_window_results_distinguish_unsupported_skipped_and_failed():
    data = registry.directory()
    (row,) = data["local_programs"]
    assert row["interface"] == "peerdrop-app/1" and row["interface_status"] == "draft"
    assert row["assessment"] in {"historical", "draft-self-reported"}
    assert {slot: prog["version"] for slot, prog in row["programs"].items()} == {
        "oldest": "0.3.0",
        "previous": "0.3.1",
        "current": "0.3.2",
    }
    assert row["summary"] == {"pass": 15, "unsupported": 5, "skipped": 2, "fail": 0}
    assert (OUT / row["report"]).is_file()
    assert row["report"] in "\n".join(registry.table(data))
    assert registry.directory(search="0.3.2")["local_programs"] == [row]


@pytest.fixture
def window():
    return registry.read(OUT / registry.LOCAL_PROGRAM_REPORTS[0])


def judge_window(report, *, current=None, review=None, today=date(2026, 12, 31)):
    report["summary"] = {s: sum(c["status"] == s for c in report["cases"]) for s in registry.LOCAL_PROGRAM_STATUSES}
    return registry.local_program_entry(report, current or report["contract_blake3"], review, today)


def test_local_program_window_needs_every_case_and_a_current_contract(window):
    assert judge_window(window)["assessment"] == "draft-self-reported"
    assert judge_window(window, current="0" * 64)["assessment"] == "historical"
    assert judge_window(window, today=date(2026, 12, 30))["assessment"] == "unknown"
    withdrawn = {"report_blake3": registry.fingerprint(window), "withdrawn": True}
    assert judge_window(window, review=withdrawn)["assessment"] == "withdrawn"

    window["cases"][0] |= {"status": "skipped", "outcome": "external_binaries_not_run_here", "prompts": 0}
    assert judge_window(window)["assessment"] == "incomplete"
    window["cases"][0] |= {"status": "fail", "outcome": "unconfirmed"}
    assert judge_window(window)["assessment"] == "failed"
    del window["cases"][0]
    assert judge_window(window)["assessment"] == "incomplete"
    window["summary"]["pass"] += 1
    assert registry.local_program_entry(window, "0" * 64, None, date(2026, 12, 31))["assessment"] == "unknown"


@pytest.mark.parametrize(
    "field, value",
    [
        ("id", "private-example"),
        ("case", "private-example"),
        ("direction", "private-example"),
        ("adapter_version", "private-example"),
        ("outcome", "private-example"),
        ("outcome", []),
        ("outcome", "failed"),
        ("from_program", "9.9.9"),
        ("status", "unsupported"),
        ("prompts", 0),
        ("checked", True),
        ("private-example", 1),
    ],
)
def test_local_program_case_must_match_the_window(window, field, value):
    window["cases"][0][field] = value
    entry = judge_window(window)
    assert entry["assessment"] == "unknown" and "private-example" not in json.dumps(entry)


def test_local_program_window_refuses_other_apps_builds_and_status(window):
    def judge(**change):
        entry = judge_window(window | change)
        assert "private-example" not in json.dumps(entry)
        return entry["assessment"]

    assert judge(app_build=window["app_build"] | {"file": "interop/private-example"}) == "unknown"
    assert judge(programs=dict.fromkeys(window["programs"], window["programs"]["current"])) == "unknown"
    assert judge(cases=[*window["cases"], window["cases"][0]]) == "unknown"
    assert judge(interface="peerdrop-app/2") == "unknown"
    if registry.APP_INTERFACE["status"] == "draft":
        assert judge(interface_status="stable") == "unknown"
