"""The published reports: valid, the same as what the page says, and nothing private in them."""

import json
import shutil

import compatibility
import pytest
import registry  # noqa: F401 - before a test changes OUT, which registry copies
from compatibility import ALL_REPORTS, OUT, PRIVATE, REPORTS, published, readme, results, stale_reports, stored
from jsonschema import Draft202012Validator
from kit import REPORT, contract


@pytest.mark.parametrize("name", REPORTS)
def test_a_published_report_is_whole_and_holds_nothing_private(name):
    report = stored()[name]
    Draft202012Validator(REPORT).validate(report)
    role, adapter = REPORTS[name]
    assert (report["role"], report["peer"]["adapter"]) == (role, adapter)
    assert report["rules"] and report["summary"]["pass"]
    report["kit"]["contract_blake3"] = ""
    assert not PRIVATE.search(json.dumps(report))


@pytest.mark.parametrize("mode", ["durable", "handed_off"])
def test_browser_evidence_is_scoped_and_uses_the_same_contract(mode):
    report = json.loads((OUT / f"browser-{mode}.json").read_text("utf-8"))
    Draft202012Validator(REPORT).validate(report)
    assert report["role"] == "browser-peer" and report["peer"]["storage"] == mode
    assert report["verdict"] == "partial" and not report["rules"]
    assert report["checks"] and all(check["status"] == "pass" for check in report["checks"])
    assert all(report["kit"] == native["kit"] for native in stored().values())
    report["kit"]["contract_blake3"] = ""
    assert not PRIVATE.search(json.dumps(report))


def test_the_page_says_what_the_reports_say():
    page = (OUT / "README.md").read_text("utf-8")
    assert page == readme(stored())
    assert not PRIVATE.search(page)


def test_stale_reports_are_named(tmp_path):
    for name in ALL_REPORTS:
        (tmp_path / f"{name}.json").write_text(json.dumps({"kit": {"contract_blake3": contract()}}), "utf-8")
    assert stale_reports(tmp_path) == []
    (tmp_path / "peerdrop-py.json").write_text(json.dumps({"kit": {"contract_blake3": "0" * 64}}), "utf-8")
    (tmp_path / "browser-durable.json").unlink()
    assert stale_reports(tmp_path) == ["peerdrop-py", "browser-durable"]


def test_the_page_can_be_made_from_reports_older_than_the_rules():
    reports = stored()
    rules = reports["peerdrop-py"]["rules"]
    rules.remove(next(r for r in rules if r["id"] == "link.policy"))
    rules.append({"id": "gone.rule", "status": "fail", "reason": "x"})
    page = results(reports)
    assert "not in this report" in next(line for line in page.splitlines() if line.startswith("| `link.policy`"))
    assert "gone.rule" not in page


def test_write_docs_makes_every_page_again_and_drops_old_badges(tmp_path, monkeypatch):
    shutil.copytree(OUT, tmp_path, dirs_exist_ok=True)
    (tmp_path / "dashboard.md").write_text("old", "utf-8")
    (tmp_path / "badges/pair-000000000000.svg").write_text("old", "utf-8")
    monkeypatch.setattr(compatibility, "OUT", tmp_path)
    compatibility.write_docs()
    for made in ("README.md", "dashboard.md"):
        assert (tmp_path / made).read_text("utf-8") == (OUT / made).read_text("utf-8")
    assert {p.name for p in (tmp_path / "badges").iterdir()} == {p.name for p in (OUT / "badges").iterdir()}


def failing(reason="x"):
    report = stored()["clean-room-sender"]
    check = report["checks"][-1]
    check |= {
        "status": "fail",
        "reason": reason,
        "expected": "x",
        "actual": "pdt_x",
        "seconds": 1.5,
    }
    check |= {
        "next_command": "C:/Users/alice/kit.py",
        "peer_log": "/home/alice/tax.pdf",
    }
    return report, check["test_id"]


def test_a_failed_check_stays_without_what_the_peer_said():
    report, id = failing("at 203.0.113.7")
    made = published(report, ["adapter"], "0" * 40)
    check = next(c for c in made["checks"] if c["test_id"] == id)
    assert check["status"] == "fail" and check["next_command"].endswith(f"--only {id} -- adapter")
    assert not PRIVATE.search(json.dumps(check)) and "alice" not in json.dumps(check)


def test_a_wsl_kernel_build_is_published_without_an_address_shaped_number():
    report = stored()["peerdrop-cli"]
    report["environment"].update(system="Linux", release="6.18.58.1-microsoft-standard-WSL2")
    made = published(report, ["adapter"], "0" * 40)
    assert made["environment"]["release"] == "6.18.58 (WSL2 build 1)"
    assert not PRIVATE.search(made["environment"]["release"])


@pytest.mark.parametrize("release", ["203.0.113.7", "6.18.58.1-microsoft-standard-WSL2-203.0.113.7"])
def test_an_unrecognized_address_in_the_kernel_release_is_still_refused(release):
    report = stored()["peerdrop-cli"]
    report["environment"].update(system="Linux", release=release)
    with pytest.raises(ValueError, match="not published") as error:
        published(report, ["adapter"], "0" * 40)
    assert "203.0.113.7" not in str(error.value)


@pytest.mark.parametrize(
    "text",
    ["C:\\Users\\alice", "/home/alice/x", "203.0.113.7:1", "pdt_abc", "6b1f" * 16],
)
def test_a_report_with_something_private_is_not_written(text):
    report, _ = failing()
    report["checks"][0] |= {"status": "unsupported", "reason": f"no {text}"}
    with pytest.raises(ValueError, match="not published"):
        published(report, ["adapter"], "0" * 40)
