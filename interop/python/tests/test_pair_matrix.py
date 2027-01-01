"""Missing, stale and failed pair evidence cannot be published as a green matrix."""

import asyncio
import json
from copy import deepcopy
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock

import interruption_matrix as interrupted
import pair_matrix as matrix
import pytest


@pytest.mark.parametrize("missing", [None, "bytes_match", "saved_receipt"])
def test_clean_room_has_separate_evidence(monkeypatch, missing):
    async def exchange(program, job, **options):
        evidence = {"bytes_match": True, "saved_receipt": True}
        if missing and job == "rust-to-clean-room":
            del evidence[missing]
        return evidence

    monkeypatch.setattr(matrix, "exchange", exchange)
    monkeypatch.setattr(matrix, "rust_version", lambda _: None)
    report = asyncio.run(matrix.run(Path(__file__), scope="clean-room"))
    assert report["verdict"] == ("fail" if missing else "pass")
    assert report["builds"].keys() == {"clean-room", "rust"}
    assert [c["id"] for c in report["cells"]] == ["clean-room-to-rust", "rust-to-clean-room"]
    assert not matrix.passed(report, report["contract_blake3"])
    assert not matrix.delivered(report["cells"][0])


def test_clean_room_partial_keeps_private_failure_out(monkeypatch):
    async def fail(*args):
        raise ValueError("private invitation")

    monkeypatch.setattr(matrix, "minimal_exchange", fail)
    monkeypatch.setattr(matrix, "rust_version", lambda _: None)
    report = asyncio.run(matrix.run(Path(__file__), only="clean-room-to-rust", scope="clean-room"))
    assert report["verdict"] == "partial"
    assert [c["status"] for c in report["cells"]] == ["error", "skipped"]
    assert "private invitation" not in json.dumps(report)


def test_clean_room_real_pairs_and_control(built_cli):
    assert matrix.prepare_clean_room()
    report = asyncio.run(matrix.run(built_cli, scope="clean-room"))
    assert report["verdict"] == "pass", report
    control = asyncio.run(matrix.run(built_cli, scope="clean-room", accept=False))
    seen = [(c["status"], c.get("bytes_match"), c.get("saved_receipt")) for c in control["cells"]]
    assert control["verdict"] == "fail" and seen == [("fail", False, False)] * 2, control


@pytest.fixture
def result(tmp_path, monkeypatch):
    async def success(program, job):
        case = matrix.JOBS[job][1]
        if case in ("refuse", "cancel"):
            outcome = "user_declined" if case == "refuse" else "cancelled"
            return {"inbox_empty": True, "outcome": outcome, "negotiated": ["multi_transfer"]}
        return {"bytes_match": True, "saved_receipt": True, "negotiated": ["multi_transfer"]}

    monkeypatch.setattr(matrix, "rust_version", lambda program: None)
    monkeypatch.setattr(matrix, "exchange", success)
    return asyncio.run(matrix.run(Path(__file__)))


def test_replacing_the_executable_invalidates_the_report(tmp_path, monkeypatch):
    program = tmp_path / "peer"
    program.write_bytes(b"first")

    async def replace(program, job):
        program.write_bytes(b"other")
        return {"bytes_match": True, "saved_receipt": True, "negotiated": []}

    monkeypatch.setattr(matrix, "rust_version", lambda _: None)
    monkeypatch.setattr(matrix, "exchange", replace)
    with pytest.raises(OSError, match="executable changed"):
        asyncio.run(matrix.run(program, only="python-to-rust"))


def test_uncommitted_python_changes_are_not_credited_to_head(tmp_path, monkeypatch):
    source = tmp_path / "peerdrop_py"
    source.mkdir()
    (source / "peer.py").write_text("changed")
    (tmp_path / "uv.lock").write_text("")
    (tmp_path / "pyproject.toml").write_text('[project]\nversion = "0.1.0"')
    monkeypatch.setattr(matrix, "HERE", tmp_path)
    monkeypatch.setattr(matrix, "rust_version", lambda _: None)

    def git(args, **kwargs):
        return SimpleNamespace(returncode=0, stdout=" M peerdrop_py/peer.py" if "status" in args else "a" * 40)

    monkeypatch.setattr(matrix.subprocess, "run", git)
    build = matrix.build_ids(Path(__file__), None)["python"]
    assert build["revision"] is None and build["blake3"]


def test_pair_evidence_is_distinct_from_a_role_pass(result):
    digest = result["contract_blake3"]
    assert matrix.passed(result, digest)
    assert not matrix.passed(result, "0" * 64)
    for cell in result["cells"]:
        assert cell["rerun"].endswith("--only " + cell["id"])
    assert not matrix.passed({**result, "cells": result["cells"][:1]}, digest)
    assert not matrix.passed({**result, "cells": [result["cells"][0]] * 2}, digest)
    assert not matrix.passed({**result, "verdict": "partial"}, digest)
    assert not matrix.passed({**result, "builds": {}}, digest)


def test_evidence_needs_every_field_and_each_real_role(result):
    digest = result["contract_blake3"]
    assert [c["id"] for c in result["cells"]] == list(matrix.JOBS)
    for cell in result["cells"]:
        assert (cell["sender"], cell["receiver"]) == matrix.DIRECTIONS[cell["direction"]]
    for part in (result, *result["builds"].values(), *result["cells"]):
        for key in list(part):
            value = part.pop(key)
            assert not matrix.passed(result, digest), key
            part[key] = value
    for broken in (None, [], {"python": None}, {"python": [], "rust": {}}):
        assert not matrix.passed({**result, "builds": broken}, digest)
    assert not matrix.passed(result | {"version": True}, digest)
    assert not matrix.passed(result | {"kit": "future"}, digest)
    result["builds"]["rust"]["revision"] = "latest"
    assert not matrix.passed(result, digest)


def test_compare_against_the_original_file_even_if_the_source_disappears(monkeypatch):
    async def vanished(program, folder, peer, source, inbox):
        source.unlink()
        inbox.mkdir()
        return "saved", None

    peer = SimpleNamespace(endpoint=SimpleNamespace(close=AsyncMock()))
    monkeypatch.setattr(matrix.Receiver, "open", AsyncMock(return_value=peer))
    monkeypatch.setattr(matrix, "to_python", vanished)
    observation = asyncio.run(matrix.exchange(None, "rust-to-python"))
    assert observation["saved_receipt"] and not observation["bytes_match"]
    peer.endpoint.close.assert_awaited_once()


@pytest.mark.parametrize(
    "key, value",
    [
        ("status", "skipped"),
        ("status", "fail"),
        ("status", "timeout"),
        ("bytes_match", False),
        ("saved_receipt", False),
        ("negotiated", []),
        ("negotiated", ["multi_transfer", "multi_transfer"]),
        ("receiver", "agent-cli"),
        ("sender", "full-peer"),
        ("rerun", "a different command"),
    ],
)
def test_both_observations_are_required_in_each_direction(result, key, value):
    result["cells"][1][key] = value
    assert not matrix.passed(result, result["contract_blake3"])


def test_failed_reproduction_is_private_and_other_direction_stays_skipped(monkeypatch):
    async def failed(program, direction):
        assert direction == "python-to-rust"
        raise RuntimeError("private diagnostic " + str(program))

    monkeypatch.setattr(matrix, "rust_version", lambda program: None)
    monkeypatch.setattr(matrix, "exchange", failed)
    report = asyncio.run(matrix.run(Path(__file__), only="python-to-rust"))
    assert [cell["status"] for cell in report["cells"]] == ["error"] + ["skipped"] * (len(matrix.JOBS) - 1)
    assert report["verdict"] == "partial"
    text = json.dumps(report)
    assert "private diagnostic" not in text and str(Path(__file__).parent) not in text


def test_real_peer(built_cli):
    report = asyncio.run(matrix.run(built_cli))
    assert matrix.passed(report, matrix.kit.contract()), report


def test_interrupted_pairs_real(built_cli):
    report = asyncio.run(interrupted.run(built_cli))
    assert report["verdict"] == "pass", report
    assert [cell["id"] for cell in report["cells"]] == [cell["id"] for cell in interrupted.cells(None)]
    assert all(cell["status"] == "pass" for cell in report["cells"])


def test_interrupted_pairs_control_is_caught(built_cli):
    report = asyncio.run(interrupted.run(built_cli, only="python-to-rust-cut-current", control=True))
    assert report["verdict"] == "fail", report
    assert {cell["direction"] for cell in report["cells"]} == {"python-to-rust"}
    cell = next(cell for cell in report["cells"] if cell["id"] == "python-to-rust-cut-current")
    assert (cell["status"], cell["initial_saved"], cell["final_saved"]) == ("fail", True, True)


@pytest.mark.parametrize(
    "reply,claim",
    [
        (None, False),
        ({"items": [{"status": "unconfirmed"}], "error": "connection_lost"}, False),
        ({"items": [{"status": "saved"}], "error": "connection_lost"}, True),
        ({"ok": False, "reason": "unconfirmed", "last_problem": "timeout"}, False),
        ({"ok": False, "items": {"counts": {"not_delivered": 1}}}, False),
        ({"ok": False, "state": "partial", "items": {"counts": {"saved": 1}}}, True),
        ({"ok": True, "state": "arrived"}, True),
    ],
)
def test_a_saved_claim_counts_even_beside_an_error(reply, claim):
    assert interrupted.claimed(reply) is claim


def test_half_a_file_in_the_inbox_is_seen_after_an_interruption(built_cli, tmp_path, monkeypatch):
    finish = interrupted.finish_python_send

    async def leave_half(process):
        (tmp_path / "in" / "half.bin").write_bytes(b"half")
        return await finish(process)

    monkeypatch.setattr(interrupted, "finish_python_send", leave_half)
    evidence = asyncio.run(interrupted.exchange(built_cli, "python-to-rust", "cut", tmp_path))
    assert evidence["initial_file"] and not interrupted.passed(evidence, "cut")


def test_interrupted_rerun_names_the_previous_release(monkeypatch):
    monkeypatch.setattr(interrupted, "run_cell", AsyncMock(return_value={"status": "pass"}))
    monkeypatch.setattr(matrix, "rust_version", lambda _: None)
    report = asyncio.run(interrupted.run(Path(__file__), previous=Path(__file__)))
    assert len(report["cells"]) == 18
    assert all(("--previous" in cell["rerun"]) == (cell["build"] == "previous") for cell in report["cells"])


def test_interruption_observations_need_every_outer_fact():
    evidence = {
        "initial_saved": False,
        "initial_file": False,
        "final_saved": True,
        "one_file": True,
        "bytes_match": True,
    }
    assert interrupted.passed(evidence, "cut")
    assert interrupted.passed(evidence | {"initial_file": True}, "lost-receipt")
    for fault, change in [
        ("cut", {"initial_saved": True}),
        ("cut", {"initial_file": True}),
        ("lost-receipt", {"initial_file": False}),
        ("cut", {"final_saved": False}),
        ("cut", {"one_file": False}),
        ("cut", {"bytes_match": False}),
    ]:
        assert not interrupted.passed(evidence | change, fault)
    assert len(interrupted.cells("previous")) == 18
    assert {cell["build"] for cell in interrupted.cells("previous")} == {"current", "previous"}


@pytest.mark.parametrize("job", ["python-to-rust-refuse", "rust-to-python-refuse", "rust-to-python-cancel"])
@pytest.mark.parametrize("field,value", [("inbox_empty", False), ("outcome", "saved")])
def test_negative_case_needs_both_observations(result, job, field, value):
    cell = next(c for c in result["cells"] if c["id"] == job)
    cell[field] = value
    assert not matrix.passed(result, matrix.kit.contract())


def test_legacy_file_claims_compare_by_id_without_implying_new_cases(result):
    old = json.loads((matrix.HERE.parents[1] / "docs/audits/2026-12-26-pair-windows.json").read_text())
    assert matrix.passed(old, old["contract_blake3"])
    result["os"] = old["os"]
    result["contract_blake3"] = old["contract_blake3"]
    for cell in result["cells"]:
        cell["negotiated"] = old["cells"][0]["negotiated"]
    result["cells"].reverse()
    comparison = matrix.compare(old, result)
    assert comparison["verdict"] == ("pass" if matrix.kit.contract() == old["contract_blake3"] else "alert")
    assert [c["base"] for c in comparison["cells"]] == ["pass", "pass"] + ["missing"] * 4
    assert matrix.compare(result, old)["verdict"] == "alert"


def test_per_cell_losses_stay_alerts_with_private_explanations(result):
    base = deepcopy(result)
    base["cells"][0]["negotiated"].append("pause")
    result["cells"][1]["saved_receipt"] = False
    result["cells"].pop()
    result["cells"][2]["status"] = "skipped"
    comparison = matrix.compare(base, result, {"python-to-rust": "private reason", "rust-to-python": " "})
    assert comparison["verdict"] == "alert" and "private reason" not in json.dumps(comparison)
    rows = comparison["cells"]
    assert rows[0]["lost_features"] == ["pause"] and not rows[0]["needs_explanation"]
    assert [c["candidate"] for c in rows if c["needs_explanation"]] == ["invalid", "skipped", "missing"]


def test_comparison_needs_matching_scope_and_both_full_reports(result):
    assert matrix.compare(result, result)["verdict"] == "pass"
    for broken in (
        None,
        [],
        {"version": True},
        result | {"verdict": "partial"},
        result | {"contract_blake3": "0" * 64},
        result | {"os": "private-example"},
        result | {"os": "Linux" if result["os"] == "Windows" else "Windows"},
    ):
        comparison = matrix.compare(broken, result)
        assert comparison["verdict"] == "alert"
        assert "private-example" not in json.dumps(comparison)
        assert matrix.compare(result, broken)["verdict"] == "alert"


@pytest.mark.parametrize(("scope", "expected"), [("browser", "unsupported"), ("clean-room", "pass")])
def test_compare_other_peers_checks_both_directions_and_keeps_refusals_separate(scope, expected, result):
    path = matrix.HERE.parents[1] / f"docs/protocol/compatibility/pairs/2026-12-28-{scope}-windows.json"
    base = json.loads(path.read_text())
    base["contract_blake3"] = matrix.kit.contract()
    candidate = deepcopy(base)
    candidate["cells"].reverse()
    compared = matrix.compare(base, candidate)
    assert compared["verdict"] == expected
    assert [row["id"] for row in compared["cells"]] == list(matrix.SCOPES[scope])
    assert all(row["candidate"] == expected and f"--{scope}" in row["rerun"] for row in compared["cells"])
    assert not matrix.passed(base, matrix.kit.contract())
    for other in (result, base | {"scope": []}, base | {"network": "loopback"}, base | {"outside_focus": {}}):
        assert not matrix.compare(base, other)["comparable"]
        assert not matrix.compare(other, base)["comparable"]
    first, second = base["cells"]
    for change in (
        {"status": "skipped"},
        {"sender": "private-example"},
        {"refused_route" if scope == "browser" else "saved_receipt": 1},
        {"inbox_empty" if scope == "browser" else "bytes_match": False},
        {"extra": "private-example"},
    ):
        broken = base | {"cells": [first | change, second]}
        alert = matrix.compare(base, broken)
        assert alert["verdict"] == "alert" and alert["cells"][0]["needs_explanation"]
        assert "private-example" not in json.dumps(alert)
    for change in (
        {"cells": [first]},
        {"cells": [first, first, second]},
        {"verdict": "partial"},
        {"builds": base["builds"] | {"web" if scope == "browser" else "clean-room": {"blake3": "broken"}}},
    ):
        assert matrix.compare(base, base | change)["verdict"] == "alert"
        assert matrix.compare(base | change, base)["verdict"] == "alert"


def browser_relay_report():
    path = matrix.HERE.parents[1] / "docs/protocol/compatibility/pairs/2026-12-30-volunteer-browser-linux.json"
    report = json.loads(path.read_text())
    report["contract_blake3"] = matrix.kit.contract()
    return report


def test_browser_relay_comparison_joins_every_cell():
    base = browser_relay_report()
    candidate = deepcopy(base)
    candidate["cells"].reverse()
    compared = matrix.compare(base, candidate)
    assert compared["verdict"] == "pass" and compared["comparable"]
    assert [row["id"] for row in compared["cells"]] == matrix.RELAY_CELLS
    assert all(row["base"] == row["candidate"] and not row["lost_claim"] for row in compared["cells"])
    assert all(matrix.RELAY_RERUN in row["rerun"] for row in compared["cells"])


def test_browser_relay_lost_claim_needs_a_private_explanation():
    base = browser_relay_report()
    candidate = deepcopy(base)
    saved = next(cell for cell in candidate["cells"] if cell["route"] == "auto_volunteer")
    saved["matched_bytes"] = 0
    job = f"{saved['route']}/{saved['page_receive_mode']}/{saved['direction']}"
    comparison = matrix.compare(base, candidate)
    row = next(row for row in comparison["cells"] if row["id"] == job)
    assert comparison["verdict"] == "alert" and row["lost_claim"] and row["needs_explanation"]
    assert row["lost_bytes"] > 0
    explained = matrix.compare(base, candidate, {job: "The receiver closed early."})
    assert "The receiver closed early." not in json.dumps(explained)
    row = next(row for row in explained["cells"] if row["id"] == job)
    assert row["lost_claim"] and not row["needs_explanation"]
    assert explained["verdict"] == "alert"
    refusal = next(cell for cell in candidate["cells"] if cell["route"] == "private_only")
    refusal.update(outcome="saved", matched_bytes=1)
    alert = matrix.compare(base, candidate)
    assert alert["verdict"] == "alert"


def test_browser_relay_untested_cell_stays_visible():
    base = browser_relay_report()
    candidate = deepcopy(base)
    dropped = candidate["cells"].pop()
    job = f"{dropped['route']}/{dropped['page_receive_mode']}/{dropped['direction']}"
    comparison = matrix.compare(base, candidate)
    assert comparison["verdict"] == "alert"
    row = next(row for row in comparison["cells"] if row["id"] == job)
    assert (row["base"], row["candidate"]) == (dropped["outcome"], "untested")
    assert row["lost_claim"] and row["needs_explanation"]
    base["cells"] = [
        cell for cell in base["cells"] if f"{cell['route']}/{cell['page_receive_mode']}/{cell['direction']}" != job
    ]
    both_missing = matrix.compare(base, candidate)
    row = next(row for row in both_missing["cells"] if row["id"] == job)
    assert (row["base"], row["candidate"]) == ("untested", "untested")
    assert not row["lost_claim"]
    assert both_missing["verdict"] == "alert" and len(both_missing["cells"]) == len(matrix.RELAY_CELLS)


def test_browser_relay_rejects_mixed_or_broken_reports_without_leaking_them():
    base = browser_relay_report()
    candidate = deepcopy(base)
    candidate["cells"][0]["extra"] = "private-example"
    broken = matrix.compare(base, candidate)
    assert broken["verdict"] == "alert" and broken["cells"][0]["needs_explanation"]
    assert "private-example" not in json.dumps(broken)
    for other in (
        None,
        [],
        {"version": 2},
        base | {"private": "private-example"},
        base | {"platform": "private-example"},
        base | {"contract_blake3": "0" * 64},
        base | {"cells": base["cells"][:-1] + base["cells"][:1]},
    ):
        comparison = matrix.compare(base, other)
        assert comparison["verdict"] == "alert"
        assert "private-example" not in json.dumps(comparison)
        assert matrix.compare(other, base)["verdict"] == "alert"
    assert not matrix.compare(base, base | {"playwright": "other"}).get("comparable", True)
    assert matrix.compare(base, base | {"playwright": "other"})["verdict"] == "alert"


def test_one_bad_adapter_result_fails_only_that_job(result, monkeypatch):
    async def adapter(program, job):
        cell = next(c for c in result["cells"] if c["id"] == job)
        if job == "rust-to-python":
            cell["saved_receipt"] = False
        return cell

    monkeypatch.setattr(matrix, "exchange", adapter)
    candidate = asyncio.run(matrix.run(Path(__file__)))
    assert candidate["verdict"] == "fail"
    assert [cell["id"] for cell in candidate["cells"] if cell["status"] != "pass"] == ["rust-to-python"]


def test_mock_labels_and_contradictory_evidence_cannot_pass(result):
    assert not matrix.passed(result | {"mock": True}, matrix.kit.contract())
    result["cells"][0]["outcome"] = "cancelled"
    assert not matrix.passed(result, matrix.kit.contract())


@pytest.mark.parametrize("stop", ["sender", "server", "neither", "retry"])
def test_a_decline_is_acknowledged_once_its_sender_is_done(built_cli, tmp_path, stop):
    """A refusal already delivered stays acknowledged even if the server exits during the grace period."""
    source, inbox, home = tmp_path / "a.bin", tmp_path / "in", tmp_path / "rust"
    source.write_bytes(bytes(100))

    async def run():
        peer = await matrix.Peer.open(tmp_path / "python")
        try:
            async with asyncio.timeout(30), matrix.cli(built_cli, home, "serve", "--local", "--inbox", inbox) as server:
                target = matrix.link.parse(json.loads(await server.stdout.readline())["link"])
                local = replace(target, addrs=matrix.loopback(target.addrs), relays=[], hosts=[])
                session = await matrix.connect(peer, local, takes=False)
                try:
                    sending = asyncio.create_task(session.push(paths=[source]))
                    asked = await matrix.question(server.stdout)
                    blocked = home / "say" / ("declining-" + asked["id"])
                    if stop == "retry":
                        blocked.mkdir()
                    async with matrix.cli(built_cli, home, "decline", "--", asked["id"]) as decision:
                        if stop == "retry":
                            # A temporarily busy destination must leave the refusal pending.
                            with pytest.raises(TimeoutError):
                                await asyncio.wait_for(asyncio.shield(sending), 0.6)
                            blocked.rmdir()
                        assert (await sending)["declined"] == "user_declined"
                        # Keep the session open to separate receiving the refusal from closing.
                        with pytest.raises(TimeoutError):
                            await asyncio.wait_for(decision.wait(), 0.5)
                        if stop in {"sender", "retry"}:
                            await session.end()
                        elif stop == "server":
                            server.kill()
                            await server.wait()
                            session.conn.close(0, b"")
                        output, _ = await decision.communicate()
                    reply = json.loads(output)
                    assert decision.returncode == 0 and reply["ok"] is True, reply
                    assert (reply["id"], reply["answer"]) == (asked["id"], "decline")
                finally:
                    await session.end()
                async with matrix.cli(built_cli, home, "pending") as listed:
                    output, _ = await listed.communicate()
                if stop == "server":
                    assert json.loads(output)["reason"] == "not_serving"
                else:
                    assert json.loads(output)["pending"] == []
        finally:
            await peer.endpoint.close()

    asyncio.run(run())
    words = ("decline-", "declining-", "pending-", "answering-", "request-")
    assert not [p.name for p in (home / "say").iterdir() if p.name.startswith(words)]
    assert not inbox.exists() or not list(inbox.iterdir())


@pytest.mark.parametrize("binding", ["lan-tcp", "lan-quic"])
def test_non_rust_lan_binding_pair_and_compare(binding):
    report = asyncio.run(matrix.run(None, scope=binding))
    assert report["verdict"] == "pass", report
    assert report["binding"] == binding
    assert report["scope"] == binding
    assert report["network"] == "loopback-no-iroh"
    assert report["builds"].keys() == {"python"}
    assert [c["id"] for c in report["cells"]] == list(matrix.PYTHON_LAN)
    assert all(c["status"] == "pass" for c in report["cells"])
    assert not matrix.passed(report, report["contract_blake3"])
    assert matrix.compare(report, report)["verdict"] == "pass"

    other = "lan-quic" if binding == "lan-tcp" else "lan-tcp"
    assert not matrix.compare(report, report | {"scope": other, "binding": other})["comparable"]

    broken = deepcopy(report)
    broken["cells"][0]["saved_receipt"] = False
    alert = matrix.compare(report, broken)
    assert alert["verdict"] == "alert" and alert["cells"][0]["needs_explanation"]

    partial = asyncio.run(matrix.run(None, only="python-a-to-b", scope=binding))
    assert partial["verdict"] == "partial"
    assert [c["status"] for c in partial["cells"]] == ["pass"] + ["skipped"] * (len(matrix.PYTHON_LAN) - 1)


def test_non_rust_lan_report_is_incomparable_with_iroh(result):
    lan_report = deepcopy(result)
    lan_report.update(
        matrix.context("lan-tcp"),
        builds={"python": result["builds"]["python"]},
        outside_focus=matrix.NOT_RUN["lan-tcp"],
        cells=[],
    )
    assert not matrix.compare(lan_report, result)["comparable"]
    assert not matrix.compare(result, lan_report)["comparable"]
