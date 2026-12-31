"""Exercise the optional lab helpers without external programs, browsers or a network."""

import asyncio
from datetime import UTC, datetime
from hashlib import sha256
from importlib import import_module
import json
from pathlib import Path
import platform
from subprocess import PIPE, run
import sys
from types import SimpleNamespace

import kit
import pytest
import registry


@pytest.fixture
def study(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "studies"))
    return import_module


def test_lab_rejects_a_different_build_before_running_it(tmp_path, study):
    binary = tmp_path / "fixture"
    binary.write_bytes(b"known")
    expected = sha256(b"known").hexdigest()
    lab = study("lab")
    lab.check_binary(binary, expected)
    binary.write_bytes(b"other")
    with pytest.raises(RuntimeError, match="unexpected release binary"):
        lab.check_binary(binary, expected)


def test_the_upgrade_window_prints_a_report_that_the_directory_reads(tmp_path, study, monkeypatch, capsys):
    monkeypatch.syspath_prepend(str(registry.ROOT / "interop/local"))
    monkeypatch.chdir(tmp_path)
    upgrade = study("upgrade")
    app = tmp_path / "editor.py"
    app.write_bytes(upgrade.trials.APP.read_bytes())

    async def describe(program, home, *args):
        version = {"/oldest": "0.3.0", "/previous": "0.3.1", "/current": "0.3.2"}[program]
        commands = [{"command": "peerdrop send"}, {"command": "peerdrop check"}]
        return 0, {"ok": True, "v": 1, "version": version, "protocols": ["/peerdrop/2"], "commands": commands}

    async def exchange(root, first, second, case):
        outcome = {"decline": "declined", "cancel": "cancelled"}.get(case, "saved")
        return {"case": case, "outcome": outcome, "prompts": 1, "checked": case == "lose"}

    monkeypatch.setattr(upgrade, "APP", app)
    monkeypatch.setattr(upgrade, "invoke", describe)
    monkeypatch.setattr(upgrade, "exchange", exchange)
    monkeypatch.setattr(upgrade, "check_binary", lambda *_: None)
    monkeypatch.setattr(upgrade.platform, "machine", lambda: "x86_64")
    for number, slot in enumerate(("OLDEST", "PREVIOUS", "CURRENT")):
        monkeypatch.setenv(slot + "_SHA256", str(number) * 64)
    asyncio.run(upgrade.run_window(upgrade.trials.digest(app.read_bytes()), "0" * 64))
    report = json.loads(capsys.readouterr().out.splitlines()[-1])
    row = registry.local_program_entry(report, kit.contract(), None, datetime.now(UTC).date())
    assert row["assessment"] == "draft-self-reported"
    assert row["summary"] == {"pass": 15, "unsupported": 4, "skipped": 0, "fail": 0}


def test_slow_evidence_times_bytes_instead_of_setup_or_a_final_wait(study, monkeypatch):
    clock = study("slow")
    now = 0
    monkeypatch.setattr(clock, "monotonic_ns", lambda: now * 10**9)
    moved = clock.Movement()
    for i in range(13):
        now = 900 + 50 * i
        moved.wrote(i + 1)
    now += 10
    with pytest.raises(AssertionError):
        moved.result(13, smoke=False)  # exactly 600 s of writes
    moved.wrote(14)
    assert moved.result(14, smoke=False) == {"bytes": 14, "writes": 14, "span_ms": 610000, "max_gap_ms": 50000}
    with pytest.raises(AssertionError):
        moved.result(15, smoke=False)  # wrong byte count
    with pytest.raises(AssertionError):
        moved.wrote(14)  # a repeated progress report cannot count as movement
    now += 60
    moved.wrote(15)
    with pytest.raises(AssertionError):
        moved.result(15, smoke=False)  # a full data deadline with no bytes


@pytest.mark.parametrize("abort", [False, True])
def test_reaps_helper_and_closes_its_pipes(abort, study):
    with study("lab").child(
        "-c", "import sys; sys.stdin.read()", program=sys.executable, stdin=PIPE, stdout=PIPE
    ) as proc:
        assert proc.stdin and proc.stdout
        if not abort:
            proc.stdin.close()
            assert proc.wait(timeout=5) == 0
    assert proc.returncode is not None and proc.stdin.closed and proc.stdout.closed


@pytest.mark.skipif(sys.platform != "linux", reason="LocalSend lab uses a Linux pseudo-terminal")
def test_cancel_before_an_upload_cannot_be_evidence_of_a_checksum_rejection(study):
    # Simulate only a session that reached preparation. No socket or per-file secret.
    ls = study("localsend")
    server = object.__new__(ls.FixtureServer)
    server.session = {"sessionId": "study"}
    server.result = 422
    server.expected = "upload"
    request = SimpleNamespace(
        path=ls.PREFIX + "cancel?sessionId=study", server=server, body=bytes, reply=lambda status: None
    )
    with pytest.raises(AssertionError):
        ls.Receiver.do_POST(request)
    assert not server.complete


def test_offered_collection_passes_the_reader_of_the_other_direction(study):
    sendme = study("sendme")
    root, body = sendme.collection(sendme.TREE)
    assert sendme.verify(body, root, sendme.TREE) == sendme.TREE


@pytest.mark.skipif(
    sys.platform != "linux" or platform.machine() != "x86_64", reason="the handoff traces a Linux x86-64 program"
)
def test_ticket_reaches_a_program_without_being_on_its_command_line(study):
    # echo prints what it was given. The handoff itself checks the command line that others see.
    script = study("sendme").__file__
    ticket = "blob" + "a" * 200
    done = run(
        [sys.executable, script, "--hand-over", "/bin/echo", "first"],
        input=ticket,
        capture_output=True,
        text=True,
        timeout=20,
    )
    assert (done.returncode, done.stdout) == (0, f"first {ticket}\n")
