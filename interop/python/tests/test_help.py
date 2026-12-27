"""`--help` of every Python program here says how to run it, and does nothing else."""

import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
LISTED = subprocess.run(["git", "ls-files", "scripts", "interop"], cwd=ROOT, capture_output=True, text=True, check=True)
PROGRAMS = [
    name
    for name in LISTED.stdout.splitlines()
    if name.endswith(".py")
    # Those are modules, run with -m. An agent wrote clean-room on its own.
    and not name.endswith("__main__.py")
    and "/browser/" not in name
    and "clean-room" not in name
    and "/tests/" not in name
    and "__main__" in (ROOT / name).read_text("utf-8")
]


@pytest.mark.parametrize("name", PROGRAMS)
def test_help_shows_how_to_run_it(name, tmp_path):
    done = subprocess.run(
        [sys.executable, ROOT / name, "--help"],
        cwd=tmp_path,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=60,
    )
    assert done.returncode == 0, done.stderr
    assert Path(name).name in done.stdout
    assert list(tmp_path.iterdir()) == []


@pytest.mark.parametrize(
    "name",
    [
        "interop/local/app.py",
        "interop/local/trials.py",
        "interop/python/sidecar.py",
        "interop/python/examples/packed_pair.py",
    ],
)
def test_help_after_an_argument_precedes_imports_and_jobs(name, tmp_path):
    output = subprocess.check_output(
        [sys.executable, "-S", ROOT / name, "sample", "--help"],
        cwd=tmp_path,
        stdin=subprocess.DEVNULL,
        timeout=30,
    )
    assert Path(name).name.encode() in output, "handle --help before starting any work"
    assert not list(tmp_path.iterdir())
