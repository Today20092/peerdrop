"""The one check command: formatting, lints, every test and the live Rust/Python exchange.

    python scripts/check.py            # needs cargo-nextest and uv
    python scripts/check.py --real-timeouts --no-live

A clean commit whose files already passed is not checked again (--force does).
"""

import argparse
import os
import pathlib
import platform
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor

ROOT = pathlib.Path(__file__).resolve().parent.parent
PYTHON = ROOT / "interop" / "python"
# Since macOS 15, programs under GitHub's runner may not use multicast, so no mDNS; root may. Terminal may
# too: developer.apple.com/documentation/technotes/tn3179, github.com/actions/runner-images/issues/10924
NEEDS_ROOT = sys.platform == "darwin" and bool(os.environ.get("GITHUB_ACTIONS"))
MULTICAST = "test(=a_peer_nearby_says_its_version_and_is_sent_to_by_its_id)"


def git(*args):
    return subprocess.run(["git", *args], cwd=ROOT, text=True, capture_output=True, check=True).stdout.strip()


def step(name, *command, cwd=ROOT, env=None):
    start = time.monotonic()
    done = subprocess.run(command, cwd=cwd, env=os.environ | (env or {}), stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    log = pathlib.Path(tempfile.gettempdir()) / f"peerdrop-check-{os.getpid()}-{name.replace(' ', '-')}.log"
    log.write_bytes(done.stdout)
    ok = done.returncode == 0
    print(f"{'ok  ' if ok else 'FAIL'} {name} ({time.monotonic() - start:.0f}s)", flush=True)
    if not ok:
        tail = done.stdout.decode("utf-8", "replace").splitlines()[-60:]
        print("\n".join(tail), f"\nfull log: {log}\nrerun only this, in {cwd}: {subprocess.list2cmdline(command)}", flush=True)
    return ok


def rust(args):
    cargo = lambda name, *rest, **more: step(name, "cargo", *rest, **more)
    if not cargo("clippy", "clippy", "--locked", "--workspace", "--all-targets", "--", "-D", "warnings"):
        return False
    # The receiver gives up on a silent sender after 60 s; 8 s proves the same in less time (debug builds only).
    quick = {} if args.real_timeouts else {"PEERDROP_TEST_SILENCE": "8"}
    nextest = ["nextest", "run", "--locked", "--workspace", "--no-fail-fast"]
    ok = cargo("rust tests", *nextest, *(["-E", f"not {MULTICAST}"] if NEEDS_ROOT else []), env=quick)
    if NEEDS_ROOT:
        runner = f"CARGO_TARGET_{platform.machine().replace('arm64', 'aarch64').upper()}_APPLE_DARWIN_RUNNER"
        ok &= cargo("rust multicast test", *nextest, "-E", MULTICAST, env=quick | {runner: "sudo -n -E"})
    # nextest cannot run the benchmarks, which have no test harness.
    ok &= cargo("benchmarks", "test", "--locked", "-p", "peerdrop", "--bench", "recovery", "--bench", "paging")
    if not args.no_live and cargo("build cli", "build", "--locked", "-p", "peerdrop-cli") and cargo("build examples", "build", "--locked", "-p", "peerdrop", "--example", "pair", "--example", "share"):
        target = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
        peer = target / "debug" / ("peerdrop.exe" if os.name == "nt" else "peerdrop")
        python = ["python"]
        if NEEDS_ROOT:
            python = ["sudo", "-n", str(PYTHON / ".venv" / "bin" / "python")]
        ok &= step("live", "uv", "run", "--frozen", *python, "live_v2.py", "--peer", str(peer), cwd=PYTHON)
    return ok and (args.no_live or peer.exists())


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--force", action="store_true", help="check even if these files passed before")
    parser.add_argument("--real-timeouts", action="store_true", help="wait out the full 60 s deadline, as CI does")
    parser.add_argument("--no-live", action="store_true", help="skip the live exchange, which needs a LAN address")
    args = parser.parse_args()

    # Windows gives a redirected stdout the ANSI code page, which cannot print most failure logs.
    sys.stdout.reconfigure(encoding="utf-8")
    tree, clean = git("rev-parse", "HEAD^{tree}"), not git("status", "--porcelain")
    passed = pathlib.Path(git("rev-parse", "--path-format=absolute", "--git-common-dir")) / "peerdrop-checked"
    if clean and not args.force and passed.exists() and tree in passed.read_text().split():
        print(f"ok   these exact files passed before (tree {tree[:12]}); --force checks again")
        return 0

    start = time.monotonic()
    ok = step("format", "cargo", "fmt", "--check")
    with ThreadPoolExecutor() as pool:  # Python needs nothing from the Rust build.
        python = pool.submit(step, "python tests", "uv", "run", "--frozen", "pytest", "-q", "-n", "8", cwd=PYTHON)
        ok &= step("python lint", "uv", "run", "--frozen", "ruff", "check", ".", cwd=PYTHON)
        ok &= rust(args)
        ok &= python.result()
    print(f"{'PASSED' if ok else 'FAILED'} in {time.monotonic() - start:.0f}s")
    # Only a full run on files that did not change underneath it counts.
    if ok and clean and not args.no_live and (tree, "") == (git("rev-parse", "HEAD^{tree}"), git("status", "--porcelain")):
        with passed.open("a") as file:
            file.write(tree + "\n")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
