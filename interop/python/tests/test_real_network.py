"""Check contributed measurements as data. Never run a file from the results folder."""

import importlib.util
import json
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
spec = importlib.util.spec_from_file_location("real_network", ROOT / "scripts" / "real_network.py")
assert spec and spec.loader
network = importlib.util.module_from_spec(spec)
spec.loader.exec_module(network)


def test_published_measurements():
    for path in (ROOT / "docs/benchmarks/links").iterdir():
        assert not path.is_symlink() and path.is_file() and path.stat().st_size < 4096
        data = path.read_bytes()
        assert path.name == network.report_name(data)
        assert network.encode(json.loads(data)) == data


def test_report_emits_only_measured_facts():
    sample = {
        "way": "direct",
        "elapsed_ms": 1200,
        "rtt_ms": 0,
        "client_sent": 35,
        "client_lost": 0,
    }
    report = {
        "client": "windows",
        "server": "linux",
        "version": "0.2.0",
        "client_sha256": "b" * 64,
        "server_sha256": "c" * 64,
        "contract_blake3": "a" * 64,
        "samples": [
            dict(operation=op, files=count, file_mib=size, **sample)
            for op, count, size in [
                ("send", 1, 400),
                ("send", 1, 200),
                ("send", 1, 60),
                ("send", 24, 10),
                ("fetch", 1, 200),
            ]
        ],
    }
    assert json.loads(network.encode(report)) == report
    first = report["samples"][0]
    for change in [
        {"path": "private"},
        {"way": "192.0.2.1"},
        {"file_mib": 401},
        {"elapsed_ms": True},
        {"files": True},
        {"client_lost": 36},
        {"rtt_ms": -1},
        {"client_sent": 0},
    ]:
        with pytest.raises(ValueError):
            network.encode(report | {"samples": [first | change, *report["samples"][1:]]})
    for change in [
        {"server": "my-laptop"},
        {"client_sha256": "D" * 64},
        {"server_sha256": "c" * 63},
        {"version": "private"},
        {"contract_blake3": "invalid"},
        {"host": "private"},
        {"samples": [first]},
        {"samples": report["samples"][::-1]},
    ]:
        with pytest.raises(ValueError):
            network.encode(report | change)


def test_the_build_id_covers_the_executable(tmp_path, monkeypatch):
    import hashlib

    path = tmp_path / "peer"
    monkeypatch.setattr(network.subprocess, "check_output", lambda *args, **kwargs: "peerdrop 0.2.0\n")
    peer = network.Side(path, str(tmp_path))
    for content in (b"this build", b"another build with the same version"):
        path.write_bytes(content)
        _, version, sha256 = peer.system()
        assert version == "0.2.0"
        assert sha256 == hashlib.sha256(content).hexdigest()


def test_a_short_report_says_that_a_transfer_went_on():
    sample = {"way": "relay", "elapsed_ms": 1200, "rtt_ms": 40, "client_sent": 35, "client_lost": 1}
    report = {
        "client": "windows",
        "server": "windows",
        "version": "0.3.1",
        "client_sha256": "b" * 64,
        "server_sha256": "b" * 64,
        "contract_blake3": "a" * 64,
        "samples": [
            {"operation": "send", "files": 1, "file_kib": 8192, **sample},
            {"operation": "send", "files": 1000, "file_kib": 8, **sample},
            {"operation": "fetch", "files": 1, "file_kib": 8192, **sample},
            {"operation": "retry", "files": 1, "file_kib": 16384, "resumed_bytes": 9 << 20, **sample},
        ],
    }
    assert json.loads(network.encode(report)) == report
    *others, last = report["samples"]
    without = {key: value for key, value in last.items() if key != "resumed_bytes"}
    for row in [
        without,
        last | {"resumed_bytes": 0},
        last | {"resumed_bytes": 16 << 20},
        last | {"resumed_bytes": True},
        last | {"file_mib": 16},
        "retry",
    ]:
        with pytest.raises(ValueError):
            network.encode(report | {"samples": [*others, row]})
    with pytest.raises(ValueError):
        network.encode(report | {"samples": [others[0] | {"resumed_bytes": 5}, *others[1:], last]})


def test_the_other_side_starts_from_its_input_and_cleans_up():
    far = network.Far("-", "peerdrop", "-")
    with far.process:
        assert Path(far.root).is_dir()
        assert far.do({"do": "held"}) == 0
    assert not Path(far.root).exists()
