"""The verification kit: what it says about good, broken and missing peers, and its matrix."""

import asyncio
import json
import re
import subprocess
import sys
from pathlib import Path
from unittest.mock import Mock

import pytest
from jsonschema import Draft202012Validator
from peerdrop_kit import checks, matrix, script
from peerdrop_kit.remote import FORGETFUL
from peerdrop_kit.script import FOLDER

HERE = Path(__file__).resolve().parent
REPORT = json.loads((FOLDER / "../schema/conformance-report-v1.schema.json").read_text("utf-8"))
SPEC = (FOLDER / "../peerdrop-v2.md").read_text("utf-8")
GUIDE = (FOLDER / "../conformance.md").read_text("utf-8")


def test_reservations_are_offline_and_cannot_mask_a_test_run():
    command = [sys.executable, HERE.parent / "kit.py", "--reservations"]
    result = subprocess.run(command, capture_output=True, check=True)
    assert json.loads(result.stdout) == json.loads((FOLDER / "experiments-v2.json").read_text("utf-8"))
    combined = subprocess.run([*command, "--", "unused"], capture_output=True)
    assert combined.returncode == 2 and not combined.stdout


def kit(*args, adapter):
    command = [sys.executable, HERE.parent / "kit.py", *args, "--", "python", *map(str, adapter)]
    run = subprocess.run(command, capture_output=True, encoding="utf-8", stdin=subprocess.DEVNULL)
    return run.returncode, json.loads(run.stdout)


def test_the_commands_in_the_first_guide_end_as_it_says():
    guide = (FOLDER / "../minimal-v2.md").read_text("utf-8")
    commands = re.findall(r"^uv run .* python (interop/python/kit\.py .*)$", guide, re.M)
    ends = []
    for command in commands:
        words = [sys.executable if word == "python" else word for word in command.split()]
        run = subprocess.run([sys.executable, *words], cwd=HERE.parents[2], capture_output=True, encoding="utf-8")
        (check,) = json.loads(run.stdout)["checks"]
        ends.append((run.returncode, check["status"]))
    assert ends == [(0, "pass"), (1, "fail"), (0, "pass"), (0, "pass")]


def broken(how, role, *only):
    only = [x for id in only for x in ("--only", id)]
    return kit("--role", role, *only, adapter=[HERE / "broken_peer.py", how])


@pytest.mark.parametrize(
    "how, role, test_id, section, expected, actual",
    [
        ("wrong_trailer", "minimal-sender", "scenario.a_file_is_sent", "§1.1", "ea8f163db38682925e4491c5e58d4bb3506ef8c14eb78a86e908c5624a67200f", "0" * 64),
        ("drops_parts", "minimal-receiver", "recovery.a_partial_file_is_used_after_a_crash", "§7.2", "a kept part", "0"),
        ("tells_where", "minimal-sender", "scenario.a_file_is_sent", "§1.1", "no address of the transport", "device_name"),
        ("downgrade", "minimal-sender", "scenario.a_token_is_not_dropped_for_a_minimal_peer", "§4.4", "code 0", "offer"),
        ("false_saved", "minimal-receiver", "scenario.a_file_arrives", "§1.1", "a.txt", "{}"),
        ("writes_over", "minimal-receiver", "paths.same_place_1", "§6.3", "6f74686572", "5 bytes"),
        ("claims_a_download", "browser-peer", "scenario.a_file_arrives", "§1.1", "received", "saved"),
        ("claims_a_download", "browser-peer", "storage.acceptor", "§4.3", "[]", "bao_ranges"),
    ],
)  # fmt: skip
def test_a_broken_peer_fails_and_the_report_says_how(how, role, test_id, section, expected, actual):
    code, report = broken(how, role, test_id)
    Draft202012Validator(REPORT).validate(report)
    assert (code, report["verdict"]) == (1, "fail")
    (check,) = report["checks"]
    assert (check["test_id"], check["status"], check["spec_section"]) == (test_id, "fail", section)
    assert check["reason"]
    assert expected in json.dumps(check["expected"])
    assert actual in json.dumps(check["actual"])
    assert f"--only {test_id} " in check["next_command"]


def test_the_next_command_runs_that_one_check_again():
    _, report = broken("wrong_trailer", "minimal-sender", "scenario.a_file_is_sent", "scenario.a_declined_hello")
    assert report["summary"] == {"pass": 1, "fail": 1, "unsupported": 0}
    command = report["checks"][0]["next_command"]
    # From another folder, as it is.
    again = subprocess.run(
        command, shell=True, cwd=HERE, capture_output=True, encoding="utf-8", stdin=subprocess.DEVNULL
    )
    assert again.returncode == 1, again.stderr
    (check,) = json.loads(again.stdout)["checks"]
    assert (check["test_id"], check["status"]) == ("scenario.a_file_is_sent", "fail")


def test_a_good_peer_passes_what_it_has_and_the_rest_is_unsupported():
    only = ("--only", "scenario.a_file_arrives", "--only", "vector.snapshot.*", "--only", "recovery.a_saved*")
    code, report = kit("--role", "full-peer", *only, adapter=[HERE.parent / "adapters/python_peer.py"])
    Draft202012Validator(REPORT).validate(report)
    by_id = {c["test_id"]: c for c in report["checks"]}
    assert code == (3 if report["summary"]["unsupported"] else 0)
    assert by_id["scenario.a_file_arrives"]["status"] == "pass"
    assert by_id["recovery.a_saved_file_is_there_after_a_crash"]["status"] == "pass"
    assert not report["recovery"]["eligible"]  # only one of the two was run
    assert (report["verdict"], report["by_hand"]) == ("partial", [])


def test_a_peer_that_remembers_nothing_is_no_broken_one():
    lost = (
        "recovery.a_partial*",
        "scenario.a_cut_file_goes_on*",
        "scenario.a_saved_file_is_proved_w*",
        "scenario.a_changed_item*",
    )
    code, report = broken("forgetful", "minimal-receiver", *lost, "recovery.a_saved*")
    assert (code, report["summary"]) == (3, {"pass": 1, "fail": 0, "unsupported": 5}), [
        c for c in report["checks"] if c["status"] == "fail"
    ]
    assert {c["reason"] for c in report["checks"] if c["status"] == "unsupported"} == {FORGETFUL}


def test_a_port_stays_with_its_kind_of_address():
    """Port 2 of 127.0.0.1 may be another program's (#469)."""
    told = ["192.168.1.2:1", "10.0.0.2:1", "[2001:db8::1]:2"]
    assert script.loopback(told) == ["127.0.0.1:1", "[::1]:2"]


def test_a_peer_may_come_back_on_another_port():
    code, report = broken("moves", "minimal-receiver", "recovery.a_partial*")
    assert (code, report["summary"]["pass"]) == (0, 1), report["checks"]


def test_a_token_may_be_refused_before_the_peer_dials():
    code, report = broken("refuses_a_token", "minimal-sender", "scenario.a_token_is_not_dropped_for_a_minimal_peer")
    assert (code, report["summary"]["pass"]) == (0, 1), report["checks"]


def test_an_adapter_that_does_not_work_is_no_result():
    code, report = broken("no_adapter", "minimal-sender")
    assert code == 2 and "it broke" in report["error"]


def test_an_unknown_check_names_those_near_it():
    code, report = broken("wrong_trailer", "minimal-sender", "scenario.a_file_is_snet")
    assert code == 2 and "scenario.a_file_is_sent" in report["error"]


# --- The matrix ---


def test_every_rule_has_a_level_for_every_role_and_a_way_to_show_it():
    assert len({r["id"] for r in matrix.RULES}) == len(matrix.RULES)
    for rule in matrix.RULES:
        assert list(rule["levels"]) == list(matrix.ROLES), rule["id"]
        assert set(rule["levels"].values()) <= {"mandatory", "optional", "inapplicable"}, rule["id"]
        assert rule["checks"] or "by_hand" in rule or "later" in rule, rule["id"]
        if rule["checks"]:
            for role, level in rule["levels"].items():
                shown = matrix.checks_of(rule, role)
                assert shown or level == "inapplicable", f"{rule['id']}: no check fits {role}"


def test_a_rule_without_a_capability_asks_nothing_of_a_peer_that_has_none():
    """A fresh peer failed on these: it has to pass its role with an empty `capabilities`."""
    beyond = {"delivery_status", "manifest_ack", "range_request", "pause", "fetch"}
    for rule in matrix.RULES:
        if "capability" in rule:
            continue
        for role in ("minimal-sender", "minimal-receiver"):
            for check in matrix.checks_of(rule, role):
                for step in check.scenario["steps"] if check.scenario else ():
                    heard = step.get("hear") or {}
                    more = heard.get("type") in beyond or heard.get("manifest") or heard.get("auth")
                    assert not more and "/" not in step.get("on", ""), f"{rule['id']}: {check.id}"


def test_every_section_with_a_must_has_a_rule():
    # What is about the kit itself, or says how the rules are written.
    others = {"3", "4", "5", "6", "8", "9", "10", "12", "1", "1.1", "2"}
    sections = set(re.findall(r"^#+ ([\d.]+?)\.? ", SPEC, re.M)) - others
    covered = {r["section"][1:] for r in matrix.RULES}
    # §11.1 to §11.4, §11.6, §11.7, §11.9, §11.12 and §11.13 are outside v2.0: the rule of §11 is that they stay off.
    assert covered == sections - {"11.1", "11.2", "11.3", "11.4", "11.6", "11.7", "11.9", "11.12", "11.13"}


def test_every_check_shows_a_rule_and_every_pattern_finds_a_check():
    lost = [c.id for c in checks.ALL if not any(matrix.proves(r, c) for r in matrix.RULES)]
    assert not lost, "name these at the rule they show, in docs/protocol/conformance/rules-v2.json"
    for rule in matrix.RULES:
        for pattern in rule["checks"]:
            one = {**rule, "checks": [pattern]}
            assert any(matrix.proves(one, c) for c in checks.ALL), f"{rule['id']}: {pattern}"
    assert len({c.id for c in checks.ALL}) == len(checks.ALL)


def test_the_contract_matches_the_last_reviewed_inputs():
    from kit import contract

    versions = (HERE.parents[2] / "docs/versioning.md").read_text("utf-8")
    pins = re.findall(r"^At the `v0\.3\.0` tag, `contract_blake3` is `([0-9a-f]{64})`\.$", versions, re.M)
    assert len(pins) == 1, "keep the v0.3.0 contract in docs/versioning.md"
    reviewed = re.findall(r"^The last reviewed inputs have `contract_blake3` `([0-9a-f]{64})`\.", versions, re.M)
    assert [contract()] == reviewed, (
        "review changed inputs against `Revise version 2` in docs/versioning.md before accepting new evidence"
    )


def test_the_table_of_the_rules_is_fresh():
    assert matrix.TABLE.read_text("utf-8") == matrix.table(), "run kit.py --write-docs"


def test_the_guide_names_every_role_and_every_message_of_an_adapter():
    ops = {
        "describe",
        "open",
        "answer",
        "send",
        "cancel",
        "pause",
        "unfinished",
        "forget",
        "grant",
        "revoke",
        "vector",
        "crash",
        "asked",
        "ended",
    }
    assert not {n for n in ops | set(matrix.ROLES) if f"`{n}`" not in GUIDE}


def test_the_report_can_name_every_section():
    one = REPORT["$defs"]["section"]["pattern"]
    assert not [
        x for x in [r["section"] for r in matrix.RULES] + [c.section for c in checks.ALL] if not re.search(one, x)
    ]


def judged(announced=(), **changed):
    """The verdict on an agent-cli whose every check passed, but for `changed`."""
    rules = []
    for rule in matrix.RULES:
        rule = {k: v for k, v in rule.items() if k != "later"}  # as if the kit were complete
        results = {c.id: changed.get(rule["id"].replace(".", "_"), "pass") for c in checks.ALL}
        rules.append(matrix.judge(rule, "agent-cli", set(announced), results))
    return matrix.verdict(rules, set(announced))


def test_what_binds_a_peer():
    needed = {
        r["capability"] for r in matrix.RULES
        if "capability" in r and r["levels"]["agent-cli"] == "mandatory"
    }  # fmt: skip
    assert needed == {"token", "fetch", "delivery"}
    assert judged(needed) == "pass"
    # A mandatory rule that fails, or is not shown.
    assert judged(needed, data_checked="fail") == "fail"
    assert judged(needed, data_checked="unsupported") == "incomplete"
    # Without a capability that the role must have.
    assert judged(needed - {"token"}) == "incomplete"
    # An optional rule may be left out, but not broken.
    assert judged(needed, offer_pipe="unsupported") == "pass"
    assert judged(needed, offer_pipe="fail") == "fail"
    # An optional capability binds once it is announced.
    assert judged(needed, manifest_digest="unsupported") == "pass"
    assert judged(needed | {"paged_manifest"}, manifest_digest="unsupported") == "incomplete"


def test_a_pass_names_what_only_a_person_can_check():
    results = dict.fromkeys((c.id for c in checks.ALL), "pass")
    rules = [matrix.judge(r, "minimal-receiver", set(), results) for r in matrix.RULES]
    assert matrix.verdict(rules, set()) == "pass"
    named = {r["id"]: r for r in matrix.by_hand(rules, set())}
    assert {"receive.remote_strangers", "progress.rate", "result.saved"} <= named.keys()
    assert "token.storage" not in named  # without `token` it binds nobody
    assert named["receive.remote_strangers"]["how"].startswith("Offer over a relay")
    rules = [matrix.judge(r, "minimal-receiver", {"token"}, results) for r in matrix.RULES]
    assert {r["id"] for r in matrix.by_hand(rules, {"token"})} >= {"token.storage"}


def test_a_capability_that_the_kit_cannot_check_yet_is_never_a_pass():
    for rule in matrix.RULES:
        if "later" in rule:
            announced = {rule["capability"]} if "capability" in rule else set()
            results = dict.fromkeys((c.id for c in checks.ALL), "pass")
            assert matrix.judge(rule, "full-peer", announced, results)["status"] == "unsupported"


def test_a_browser_is_judged_by_the_storage_it_shows():
    """No rule about recovery is closed to a browser (§6.8)."""
    levels = {r["id"]: r["levels"] for r in matrix.RULES if r["id"].startswith("recovery.")}
    assert "inapplicable" not in {v["browser-peer"] for v in levels.values()}


def test_the_inbox_must_be_readable_before_it_matches(monkeypatch):
    files = Mock(side_effect=[PermissionError(), FileNotFoundError(), {"a.txt": b"ok"}])
    asyncio.run(script.wait_for("inbox", {"a.txt": b"ok"}, files))

    monkeypatch.setattr(script, "PATIENCE", 0)
    with pytest.raises(script.Mismatch, match="PermissionError") as error:
        asyncio.run(script.wait_for("inbox", {}, Mock(side_effect=PermissionError("private path"))))
    assert "private path" not in str(error.value)


def test_scenario_files_are_released_after_reading_the_failure_log(tmp_path, monkeypatch):
    import asyncio

    from kit import Kit

    async def broken(check, *, work):
        log = work / "peer.log"
        log.write_text("adapter diagnostic", encoding="utf-8")
        error = RuntimeError("test failure")
        setattr(error, "log", log)
        raise error

    peer = Kit(["nothing"], "full-peer", tmp_path)
    monkeypatch.setattr(peer, "play", broken)
    scenario = next(c for c in checks.ALL if not c.vector and not c.experiment)
    result = asyncio.run(peer.check(scenario))
    assert result["status"] == "fail"
    assert result["peer_log"] == "adapter diagnostic"
    assert not list(tmp_path.iterdir())


def test_an_experiment_is_checked_only_of_a_peer_that_implements_it(tmp_path):
    import asyncio

    from kit import Kit

    ours = [c for c in checks.ALL if c.experiment]
    assert {c.experiment for c in ours} == {
        "x-exec-mode", "x-symlink", "x-preview", "x-relay-list", "x-text-intent", "x-peerdrop-hold",
    }  # fmt: skip
    assert all(c.id.startswith("experiment.") for c in ours)
    assert not [c for c in checks.ALL if c.id.startswith("unagreed.") and "_x-" in c.id]
    kit = Kit(["nothing"], "full-peer", tmp_path)
    kit.about = {"storage": "durable"}
    got = asyncio.run(kit.check(ours[0]))
    assert got["status"] == "unsupported", got


def test_the_cli_adapter_forgets_deliveries_and_keeps_tokens(tmp_path):
    """Its `forget` does what the command does to an old delivery, and leaves the rest of the home."""
    import importlib.util

    spec = importlib.util.spec_from_file_location("peerdrop_cli", HERE.parent / "adapters/peerdrop_cli.py")

    assert spec and spec.loader
    adapter = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(adapter)
    state = tmp_path / "state"
    state.mkdir()
    gone = ["got-1.json", "gave-2.json", "will-got-1.json"]
    kept = ["token-3.json", "use-4-got-1.json", "holder-5.json", "page-6.json"]
    for name in gone + kept:
        (state / name).write_text("")
    adapter.forget(tmp_path)
    assert sorted(p.name for p in state.iterdir()) == sorted(kept)
