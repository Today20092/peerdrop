"""Missing, stale and failed pair evidence cannot be published as a green matrix."""

import asyncio
import json
import os
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pair_matrix as matrix
import pytest


@pytest.fixture
def result(tmp_path, monkeypatch):
    async def success(program, direction):
        return {"bytes_match": True, "saved_receipt": True, "negotiated": ["multi_transfer"]}

    monkeypatch.setattr(matrix, "exchange", success)
    return asyncio.run(matrix.run(Path(__file__)))


def test_pair_evidence_is_distinct_from_a_role_pass(result):
    digest = result["contract_blake3"]
    assert matrix.passed(result, digest)
    assert not matrix.passed(result, "0" * 64)
    for cell in result["cells"]:
        assert cell["rerun"].endswith("--only " + cell["direction"])
    assert not matrix.passed({**result, "cells": result["cells"][:1]}, digest)
    assert not matrix.passed({**result, "cells": [result["cells"][0]] * 2}, digest)
    assert not matrix.passed({**result, "verdict": "partial"}, digest)
    assert not matrix.passed({**result, "builds": {}}, digest)


def test_evidence_needs_every_field_and_each_real_role(result):
    digest = result["contract_blake3"]
    assert [(c["sender"], c["receiver"]) for c in result["cells"]] == [
        ("full-peer", "agent-cli"),
        ("agent-cli", "full-peer"),
    ]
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
        return True, None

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

    monkeypatch.setattr(matrix, "exchange", failed)
    report = asyncio.run(matrix.run(Path(__file__), only="python-to-rust"))
    assert [cell["status"] for cell in report["cells"]] == ["error", "skipped"]
    assert report["verdict"] == "partial"
    text = json.dumps(report)
    assert "private diagnostic" not in text and str(Path(__file__).parent) not in text


@pytest.mark.skipif(not os.getenv("PEERDROP_CLI"), reason="set PEERDROP_CLI to run live transfers")
def test_real_peer():
    report = asyncio.run(matrix.run(Path(os.environ["PEERDROP_CLI"]).resolve()))
    assert matrix.passed(report, matrix.kit.contract()), report
