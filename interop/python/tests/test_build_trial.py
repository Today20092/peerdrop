"""What the trial of docs/protocol/agent-build-trial.md gives to the builder, and what its log shows."""

import importlib.util
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
spec = importlib.util.spec_from_file_location("build_trial", ROOT / "scripts" / "peerdrop-build-trial.py")
assert spec and spec.loader
trial = importlib.util.module_from_spec(spec)
spec.loader.exec_module(trial)


def test_the_builder_gets_a_kit_that_runs_and_no_source_of_a_peer(tmp_path):
    folder = tmp_path / "trial"
    trial.up(folder)
    sources = {f.relative_to(folder).parts[2] for f in folder.rglob("*.py")}
    assert sources == {"kit.py", "peerdrop_kit"}
    assert not any(str(ROOT).encode() in f.read_bytes() for f in folder.rglob("*") if f.is_file())
    kit = [sys.executable, folder / "interop/python/kit.py", "--role", "minimal-sender", "--list"]
    assert json.loads(subprocess.run(kit, capture_output=True, check=True).stdout)


def log(tmp_path, *given):
    blocks = [{"type": "tool_use", "id": str(n), "name": "Bash", "input": g} for n, g in enumerate(given)]
    lines = [{"message": {"id": "m", "usage": {"output_tokens": 5}, "content": [b]}} for b in blocks]
    file = tmp_path / "log.jsonl"
    file.write_text("\n".join(map(json.dumps, lines)))
    return file


def test_a_log_tells_who_read_our_code(tmp_path, capsys):
    inside = {"command": f"cat {tmp_path.as_posix()}/docs/a.md llms.txt"}
    noted = {"file_path": "README.md", "content": "not peerdrop_py"}
    assert not trial.logs(tmp_path, [log(tmp_path, inside, noted)])
    out = capsys.readouterr().out
    assert '"tool_calls": 2' in out and '"output_tokens": 5' in out and "outside" not in out
    assert not trial.logs(tmp_path, [log(tmp_path, {"command": "cat C:/elsewhere/a.md"})])
    assert "outside ['C:/elsewhere/a.md']" in capsys.readouterr().out
    for command in ("cat ../peerdrop/crates/peerdrop/src/lib.rs", "python -c 'import peerdrop_py'"):
        assert trial.logs(tmp_path, [log(tmp_path, {"command": command})])
