"""scripts/check.py when a build fails: ticket 7 of docs/audits/2026-12-15-peerdrop.md."""

import importlib.util
import types
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
spec = importlib.util.spec_from_file_location("check", ROOT / "scripts" / "check.py")
assert spec and spec.loader
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)


def steps(monkeypatch, failing):
    """Stubs every step; the one named `failing` fails. Returns the names of the steps run."""
    ran = []
    monkeypatch.setattr(check, "NEEDS_ROOT", False)
    monkeypatch.setattr(check, "step", lambda name, *command, **more: ran.append(name) or name != failing)
    return ran


@pytest.mark.parametrize("failing", ["build cli", "build examples"])
def test_a_failed_build_fails_the_rust_steps_without_the_live_exchange(monkeypatch, failing):
    ran = steps(monkeypatch, failing)
    assert check.rust(types.SimpleNamespace(real_timeouts=False, no_live=False)) is False
    assert failing in ran and "live" not in ran


def test_no_live_skips_the_builds_and_keeps_the_verdict(monkeypatch):
    ran = steps(monkeypatch, None)
    assert check.rust(types.SimpleNamespace(real_timeouts=False, no_live=True)) is True
    assert not {"build cli", "build examples", "live"} & set(ran)
    steps(monkeypatch, "rust tests")
    assert check.rust(types.SimpleNamespace(real_timeouts=False, no_live=True)) is False


@pytest.mark.parametrize("real", [False, True])
def test_busy_receivers_keep_the_full_deadline(monkeypatch, real):
    calls = {}

    def record(name, *args, **kwargs):
        calls[name] = args, kwargs.get("env")
        return True

    monkeypatch.setattr(check, "step", record)
    monkeypatch.setattr(check, "NEEDS_ROOT", False)
    assert check.rust(types.SimpleNamespace(real_timeouts=real, no_live=True))
    args, env = calls["rust tests"]
    if real:
        assert not env and "-E" not in args and "busy receivers" not in calls
    else:
        assert args[-1] == "not (binary(=v2_busy))" and env["PEERDROP_TEST_SILENCE"] == "8"
        args, env = calls["busy receivers"]
        assert args[-1] == "binary(=v2_busy)" and env["PEERDROP_TEST_SILENCE"] == "60"


@pytest.mark.parametrize("failing", ["build cli", "build examples"])
def test_a_failed_build_ends_in_the_usual_failed_summary(monkeypatch, capsys, failing):
    ran = steps(monkeypatch, failing)
    monkeypatch.setattr(check, "git", lambda *args: "" if args[0] == "status" else "tree")
    monkeypatch.setattr(check, "web", lambda: (True, None))
    monkeypatch.setattr("sys.argv", ["check.py", "--force"])
    assert check.main() == 1
    assert "live" not in ran
    assert capsys.readouterr().out.splitlines()[-1].startswith("FAILED in ")
