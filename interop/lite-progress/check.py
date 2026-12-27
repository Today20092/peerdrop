"""Test a corrected copy of the archived trial client without changing the trial or its reports."""

import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--full", action="store_true", help="run every check for both minimal roles")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        app = Path(tmp) / "app"
        shutil.copytree(
            ROOT / "interop/clean-room/app", app, ignore=shutil.ignore_patterns(".venv", "__pycache__", ".pytest_cache")
        )
        subprocess.run(["git", "apply", HERE / "progress.patch"], cwd=app, check=True)
        adapter = ["uv", "run", "--frozen", "--project", app, "python", app / "adapter.py"]
        kit = ["uv", "run", "--frozen", "--project", "interop/python", "python", "interop/python/kit.py"]
        for role, side in (("minimal-sender", "initiator"), ("minimal-receiver", "acceptor")):
            select = [] if args.full else ["--only", f"malformed.{side}.progress_with_both_forms"]
            if not args.full and role == "minimal-sender":
                select += ["--only", "scenario.a_decline_no_answer", "--only", "scenario.a_decline_gremlins"]
            report = Path(tmp) / f"{role}.json"
            subprocess.run(
                [*kit, "--role", role, "--jobs", "4", "--report", report, *select, "--", *adapter], cwd=ROOT, check=True
            )


if __name__ == "__main__":
    main()
