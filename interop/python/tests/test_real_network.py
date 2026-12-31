"""Check contributed measurements as data. Never run a file from the results folder."""

import importlib.util
import json
import subprocess
import sys
from contextlib import nullcontext
from pathlib import Path
from types import SimpleNamespace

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


def test_no_shell_changes_the_folder_on_the_other_computer(tmp_path, monkeypatch):
    """`clean` deletes there, so another folder than the named one loses its content."""
    popen = subprocess.Popen
    # What ssh does: it gives its last argument to a shell.
    monkeypatch.setattr(subprocess, "Popen", lambda command, **options: popen(command[-1], shell=True, **options))
    folder = tmp_path / "bench$old%OS%"
    far = network.Far("host", "peerdrop", str(folder), f'"{sys.executable}"')
    with far.process:
        far.do({"do": "clean", "everything": True})
    assert list(tmp_path.iterdir()) == [folder]


def test_a_slow_way_has_time_to_reach_the_middle(tmp_path, monkeypatch):
    now, rate = 0.0, 0

    def start(way, name, policy, *extra):
        nonlocal rate
        rate = int(extra[1].removesuffix("K")) << 10

    def sleep(_):
        nonlocal now
        now += 10
        (tmp_path / "retry-first.jsonl").write_text(f'{{"event": "progress", "done": {int(now * rate)}}}\n')

    process = SimpleNamespace(poll=lambda: None, kill=lambda: None, communicate=lambda: None)
    here = SimpleNamespace(root=tmp_path, running={"retry": process}, start=start)
    monkeypatch.setattr(network, "time", SimpleNamespace(perf_counter=lambda: now, sleep=sleep))
    network.interrupt(here, "auto", "retry", 16 << 20, 5 * 1024 // 2)
    assert now > 1800


def test_a_slow_fetch_does_not_slow_the_send_that_is_killed(tmp_path, monkeypatch):
    rates = []

    def measure(here, far, policy, operation, files, size, unit, rate):
        rates.append(rate)
        row = {"operation": operation, "files": files, unit: size, "way": "direct", "rtt_ms": 1}
        row |= {"elapsed_ms": 10**6 if operation == "fetch" else 1000, "client_sent": 1, "client_lost": 0}
        return row | ({"resumed_bytes": 1} if operation == "retry" else {})

    side = SimpleNamespace(
        process=nullcontext(), system=lambda: ("linux", "0.3.2", "a" * 64), do=lambda job: ("linux", "0.3.2", "a" * 64)
    )
    monkeypatch.setattr(network, "Side", lambda *_: side)
    monkeypatch.setattr(network, "Far", lambda *_: side)
    monkeypatch.setattr(network, "measure", measure)
    network.contribute(
        SimpleNamespace(
            short=True, host="host", here="", there="", there_python=None, route_policy=None, report=tmp_path
        )
    )
    assert rates[-1] == 2 << 20
