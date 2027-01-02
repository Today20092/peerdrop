"""The one check command: secrets, formatting, lints, types, tests, site and the live exchange.

    uv run --frozen --project interop/python scripts/check.py
    uv run --frozen --project interop/python scripts/check.py --changed
    uv run --frozen --project interop/python scripts/check.py --only rust --real-timeouts
    uv run --frozen --project interop/python scripts/check.py --real-timeouts --no-live

The web page also needs Rust's wasm32-unknown-unknown target, a clang that can build for it, and
Chromium (`uv run playwright install --only-shell chromium` in interop/python). Without one of them its steps
are skipped, and the last line says so. GitHub (CI=true) skips nothing.

A clean commit whose files already passed is not checked again (--force does).
"""

import argparse
import contextlib
import os
import pathlib
import platform
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import tomllib
from concurrent.futures import ThreadPoolExecutor

ROOT = pathlib.Path(__file__).resolve().parent.parent
PYTHON = ROOT / "interop" / "python"
SITE = ROOT / "site"
UV_PYTHON = ("uv", "run", "--frozen", "--project", "interop/python")  # ruff.toml and ty.toml are here
# Parts of the full check that CI splits across parallel Linux jobs. Plain `scripts/check.py` runs all of them;
# test_check.py fails if a part listed here is not run by any job in `.github/workflows/check.yml`.
PARTS = ("lint", "rust", "benches", "python", "live", "browser")
WASM = "wasm32-unknown-unknown"
# Apple's own clang cannot build for wasm, and Windows does not put LLVM in the PATH.
LLVM = (None, "C:/Program Files/LLVM/bin", "/opt/homebrew/opt/llvm/bin", "/usr/local/opt/llvm/bin")
# Since macOS 15, programs under GitHub's runner may not use multicast, so no mDNS; root may. Terminal may
# too: developer.apple.com/documentation/technotes/tn3179, github.com/actions/runner-images/issues/10924
NEEDS_ROOT = sys.platform == "darwin" and bool(os.environ.get("GITHUB_ACTIONS"))
# The tests that find peers by mDNS.
MULTICAST = (
    "("
    + " | ".join(
        f"test(={name})"
        for name in (
            "a_peer_nearby_says_its_version_and_is_sent_to_by_its_id",
            "a_local_only_peer_is_found_nearby_and_sent_to_by_its_id",
            "a_peer_nearby_is_dialled_where_it_was_seen",
            "peers_that_never_answer_keep_discover_waiting_once",
            "an_app_shows_its_slot_on_its_own_endpoint",
            "advertising_stops_and_starts_again",
            "a_refresh_keeps_the_slot_and_rev_and_ends_watches",
            "a_hidden_peer_stays_hidden_through_a_refresh",
            "a_dropped_nearby_is_silent_and_leaves_no_task",
            "a_new_rev_tells_a_change_from_a_slot",
            "an_apps_own_service_runs_beside_peerdrop",
            "mdns::swarm::tests::test_change_addresses",
            "mdns::swarm::tests::a_new_peer_finds_others_with_its_first_query",
            "mdns::swarm::tests::a_peer_announces_when_its_addresses_and_txt_arrive",
        )
    )
    + ")"
)


def git(*args):
    return subprocess.run(["git", *args], cwd=ROOT, text=True, capture_output=True, check=True).stdout.strip()


def step(name, *command, cwd=ROOT, env=None, shown=0, limit=None):
    """Runs one step. `shown`: how many of its last lines to print when it passes too.
    `limit`: the seconds after which it is stopped and fails."""
    start = time.monotonic()
    log = pathlib.Path(tempfile.gettempdir()) / f"peerdrop-check-{os.getpid()}-{name.replace(' ', '-')}.log"
    with log.open("wb") as out:
        code = run_to(out, command, cwd, os.environ | (env or {}), limit)
    ok = code == 0
    print(f"{'ok  ' if ok else 'FAIL'} {name} ({time.monotonic() - start:.0f}s)", flush=True)
    lines = log.read_text("utf-8", "replace").splitlines()
    if ok and shown:
        print("\n".join(lines[-shown:]), flush=True)
    if not ok:
        print(
            "\n".join(told(lines)),
            f"\nfull log: {log}\nrerun only this, in {cwd}: {subprocess.list2cmdline(command)}",
            flush=True,
        )
    return ok


def run_to(out, command, cwd, env, limit):
    """The exit code of a command, or None if it was stopped at its limit."""
    group = limit is not None and os.name == "posix"  # so that a stop reaches what it started
    child = subprocess.Popen(
        command, cwd=cwd, env=env, stdout=out, stderr=subprocess.STDOUT, process_group=0 if group else None
    )
    try:
        return child.wait(limit)
    except subprocess.TimeoutExpired:
        if group:
            # Each pytest process writes its stack. One after another, or the texts mix. Workers first: they are the newest.
            for pid in reversed(output("pgrep", "-g", str(child.pid)).split()):
                with contextlib.suppress(ProcessLookupError):
                    os.kill(int(pid), signal.SIGABRT)
                    time.sleep(0.3)
        return None
    finally:
        if child.returncode is None:
            # macOS answers PermissionError when all of the group has ended and only waits to be collected.
            with contextlib.suppress(ProcessLookupError, PermissionError):
                os.killpg(child.pid, signal.SIGKILL) if group else child.kill()
            child.wait()


def told(lines):
    """The lines that explain a failure. A panic is printed where it happened, often far above the end."""
    hung = [n for n, line in enumerate(lines) if re.search(r"HANG in |Timeout \(\d+:|Python error: Aborted", line)]
    if hung:  # Every line of a stack, also of a library: a thread can hang there. Only pytest's own say nothing.
        pytests = r"[/\\]site-packages[/\\](_pytest|pluggy|xdist|execnet)[/\\]|Binary file .*/python"
        rest = [line for line in lines[hung[0] :] if not re.search(pytests, line)]
        return rest if len(rest) < 400 else rest[:340] + ["..."] + rest[-60:]
    # Each place and message once: a test may cause the same panic many times on purpose, before the one that fails it (#609).
    panics = {}
    for n, line in enumerate(lines):
        if "panicked at" in line:
            panics.setdefault((line.split("panicked at")[1], *lines[n + 1 : n + 2]), n)
    shown = {m for n in list(panics.values())[:20] for m in range(n, min(n + 8, len(lines)))}
    # pytest lists the skipped tests last, which would push the failure out of the end (#660).
    return [lines[n] for n in sorted(shown)] + [line for line in lines if not line.startswith("SKIPPED [")][-60:]


def output(*command, cwd=ROOT):
    try:
        return subprocess.run(command, cwd=cwd, text=True, capture_output=True).stdout.strip()
    except OSError:
        return ""


def wasm_tools():
    """What cargo needs in its environment to build the C code for wasm, or what is missing."""
    if not os.path.isdir(output("rustc", "--print", "target-libdir", "--target", WASM)):
        return None, f"Rust's target is missing: rustup target add {WASM}"
    for folder in LLVM:
        clang, ar = shutil.which("clang", path=folder), shutil.which("llvm-ar", path=folder)
        if clang and ar and "wasm32" in output(clang, "--print-targets"):
            name = WASM.replace("-", "_")
            return {f"CC_{name}": clang, f"AR_{name}": ar}, None
    return None, "no clang and llvm-ar that build for wasm: install LLVM"


def web(*, build_cli: bool = False):
    """The engine for browsers, and the web page in Chromium. Returns whether it is right, and what was skipped."""
    env, missing = wasm_tools()
    if missing:
        return not os.environ.get("CI"), f"the web page ({missing})"
    page = ("--locked", "-p", "peerdrop-web")
    if not (
        cargo(
            "wasm lints",
            "clippy",
            "--locked",
            "-p",
            "peerdrop",
            "-p",
            "peerdrop-web",
            "--features",
            "peerdrop-web/kit-vectors",  # only the compatibility reports build it
            "--target",
            WASM,
            "--",
            "-D",
            "warnings",
            env=env,
        )
        and cargo("build page", "build", *page, "--release", "--target", WASM, env=env)
        and cargo("build page tool", "build", *page, "--example", "web")
        and (not build_cli or cargo("build cli", "build", "--locked", "-p", "peerdrop-cli"))
    ):
        return False, None
    target = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
    tool = str(target / "debug" / "examples" / ("web.exe" if os.name == "nt" else "web"))
    if not step(
        "bundle page", tool, "bundle", str(target / WASM / "release" / "peerdrop_web.wasm"), str(target / "web")
    ):
        return False, None
    # executable_path names the full browser, which a headless install need not have.
    launch = "from playwright.sync_api import sync_playwright\nwith sync_playwright() as p: p.chromium.launch().close()"
    probe = subprocess.run(["uv", "run", "--frozen", "python", "-c", launch], cwd=PYTHON, capture_output=True)
    if probe.returncode:
        if b"Executable doesn't exist" in probe.stderr:
            return not os.environ.get(
                "CI"
            ), "the web page in a browser (uv run playwright install --only-shell chromium, in interop/python)"
        print(probe.stderr.decode("utf-8", "replace"))
        return False, None
    # Each one starts browsers, so only two at once. Their times show where one system is slow.
    where = {"PEERDROP_WEB": str(target / "web"), "PEERDROP_WEB_TOOL": tool}
    tests = ("uv", "run", "--frozen", "pytest", "browser", "-q", "-rs", "-n", "2", "--durations=8")
    return step("browser tests", *tests, cwd=PYTHON, env=where, shown=30), None


def cargo(name, *rest, **more):
    return step(name, "cargo", *rest, **more)


def site(*, lint_only: bool = False):
    """The Astro website: types, formatting, lint, raw-color check and build."""
    pnpm = shutil.which("pnpm")
    if not pnpm:
        return not os.environ.get("CI"), "site (pnpm is not installed)"
    if not (SITE / "node_modules").exists():
        return not os.environ.get("CI"), "site (run pnpm --dir site install)"
    if lint_only:
        ok = step("site format", pnpm, "format:check", cwd=SITE)
        ok &= step("site lint", pnpm, "lint", cwd=SITE)
        ok &= step("site colors", pnpm, "check:colors", cwd=SITE)
        return ok, None
    return step("site", pnpm, "check", cwd=SITE), None


def check_conflict_markers():
    markers = subprocess.run(["git", "grep", "-nE", "^(<{7}|>{7}) "], cwd=ROOT, text=True, capture_output=True).stdout
    if markers:
        print(f"FAIL conflict markers of a merge\n{markers}", flush=True)
        return False
    return True


def check_secrets():
    return step("secrets", sys.executable, str(ROOT / "scripts" / "check_secrets.py"))


def resolve_base(base: str) -> str:
    if base:
        done = subprocess.run(["git", "rev-parse", "--verify", "--quiet", base], cwd=ROOT, capture_output=True)
        if done.returncode != 0:
            raise SystemExit(f"FAIL --changed: unknown base ref {base!r}")
        return base
    if (
        subprocess.run(
            ["git", "rev-parse", "--verify", "--quiet", "origin/main"], cwd=ROOT, capture_output=True
        ).returncode
        == 0
    ):
        return "origin/main"
    return "HEAD"


def changed_files(base: str) -> tuple[str, list[str]]:
    resolved = resolve_base(base)
    files: set[str] = set()
    commands = [
        ["git", "diff", "--name-only", "--no-renames", "-z", f"{resolved}...HEAD"],
        ["git", "diff", "--name-only", "--no-renames", "-z"],
        ["git", "diff", "--cached", "--name-only", "--no-renames", "-z"],
        ["git", "ls-files", "--others", "--exclude-standard", "-z"],
    ]
    for cmd in commands:
        done = subprocess.run(cmd, cwd=ROOT, capture_output=True)
        if done.returncode != 0:
            err = done.stderr.decode("utf-8", "replace").strip()
            raise SystemExit(f"FAIL --changed: {' '.join(cmd)} failed ({err or f'exit {done.returncode}'})")
        for raw in done.stdout.split(b"\x00"):
            if raw:
                files.add(raw.decode("utf-8", "surrogateescape").replace("\\", "/"))
    return resolved, sorted(files)


CLI_DOC_TEST_FILES = frozenset(
    {
        ".claude-plugin/marketplace.json",
        "AGENTS.md",
        "llms.txt",
        "README.md",
        "docs/README.md",
        "docs/commands.md",
        "docs/protocol/agent-trials.md",
        "docs/protocol/README.md",
        "crates/peerdrop-cli/README.md",
        "crates/peerdrop-cli/skill/SKILL.md",
        "skills/implement-peerdrop/SKILL.md",
        "skills/contribute-peerdrop/SKILL.md",
    }
)


def rust_targeted(args, crates: list[str]) -> bool:
    targets = ["--workspace"] if not crates else [item for crate in crates for item in ("-p", crate)]
    if not cargo("format", "fmt", "--check"):
        return False
    if getattr(args, "lint_only", False):
        return True
    if not cargo("clippy", "clippy", "--locked", *targets, "--all-features", "--all-targets", "--", "-D", "warnings"):
        return False
    quick = {} if args.real_timeouts else {"PEERDROP_TEST_SILENCE": "8"}
    nextest = ["nextest", "run", "--locked", "--all-features", *targets, "--no-fail-fast", "--no-tests=pass"]
    has_core = not crates or "peerdrop" in crates
    has_multicast = has_core or "peerdrop-cli" in crates
    excluded = [MULTICAST] if (NEEDS_ROOT and has_multicast) else []
    if quick and has_core:
        excluded.append("binary(=v2_busy)")
    filters = ["-E", f"not ({' | '.join(excluded)})"] if excluded else []
    ok = cargo("rust tests", *nextest, *filters, env=quick)
    if quick and has_core:
        ok &= cargo("busy receivers", *nextest, "-E", "binary(=v2_busy)", env={"PEERDROP_TEST_SILENCE": "60"})
    if NEEDS_ROOT and has_multicast:
        runner = f"CARGO_TARGET_{platform.machine().replace('arm64', 'aarch64').upper()}_APPLE_DARWIN_RUNNER"
        ok &= cargo("rust multicast test", *nextest, "-E", MULTICAST, env=quick | {runner: "sudo -n -E"})
    return ok


def changed_crates(files: list[str], root: pathlib.Path = ROOT) -> list[str]:
    """The workspace crates that hold a changed file, and those that use one of them."""
    members = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["members"]
    changed = {m for m in members if any(f.startswith(f"{m}/") for f in files)}
    names = "|".join(re.escape(m.rsplit("/", 1)[1]) for m in changed)
    # shortcut: one step up; follow the users of users when a crate has some.
    manifests = {m: (root / m / "Cargo.toml").read_text(encoding="utf-8") for m in members}
    users = {m for m, manifest in manifests.items() if names and re.search(rf"^({names}) *=", manifest, re.M)}
    return [m.rsplit("/", 1)[1] for m in members if m in changed | users]


def run_changed(args) -> int:
    start = time.monotonic()
    base, files = changed_files(args.changed)
    lint_only = getattr(args, "lint_only", False)

    protocol_touched = any(f.startswith("docs/protocol/") for f in files)
    py_touched = protocol_touched or any(
        f.endswith(".py")
        or f.startswith(("interop/python/", "interop/rtc/", "interop/web/", "scripts/"))
        or f in ("ruff.toml", "ty.toml")
        for f in files
    )
    py_full_tests = protocol_touched or any(
        f.startswith(("interop/python/", "interop/rtc/", "interop/web/", "scripts/")) for f in files
    )
    script_tests: set[str] = {
        f
        for f in files
        if f.endswith(".py")
        and not f.startswith("interop/python/")
        and (pathlib.PurePosixPath(f).name.startswith("test_") or pathlib.PurePosixPath(f).name.endswith("_test.py"))
        and (ROOT / f).is_file()
    }
    if "scripts/check_secrets.py" in files and (ROOT / "scripts" / "test_check_secrets.py").is_file():
        script_tests.add("scripts/test_check_secrets.py")

    cli_docs_touched = any(f in CLI_DOC_TEST_FILES for f in files)
    rust_config_files = ("Cargo.toml", "Cargo.lock", "clippy.toml", "rustfmt.toml")
    rust_touched = (
        protocol_touched
        or cli_docs_touched
        or any(f.endswith(".rs") or f.startswith("crates/") or f in rust_config_files for f in files)
    )
    touched_crates: list[str] = []
    if rust_touched:
        root_or_core = protocol_touched or any(
            f in rust_config_files or f.startswith("crates/peerdrop/") for f in files
        )
        # Every other crate uses the core `peerdrop` crate (or protocol docs/fixtures),
        # so a change there checks the whole workspace.
        if not root_or_core:
            touched_crates += changed_crates(files)
            if cli_docs_touched and "peerdrop-cli" not in touched_crates:
                touched_crates.append("peerdrop-cli")

    web_touched = any(f.startswith(("crates/peerdrop-web/", "interop/web/", "interop/python/browser/")) for f in files)
    site_touched = any(
        f.startswith(("site/", "docs/", "brand/", "skills/", "crates/peerdrop-cli/skill/"))
        or f == "SECURITY.md"
        or (f.startswith("crates/") and f.endswith("/README.md") and f.count("/") == 2)
        for f in files
    )

    areas = ["secrets", "conflicts"]
    if py_touched:
        areas.append("python")
    if rust_touched:
        areas.append("rust(" + (", ".join(touched_crates) if touched_crates else "workspace") + ")")
    if web_touched and not lint_only:
        areas.append("web")
    if site_touched and not args.no_site:
        areas.append("site")
    mode_label = "changed-lint-only" if lint_only else "changed-only"
    print(f"{mode_label} (base {base}, {len(files)} file(s)): checking {', '.join(areas)}", flush=True)

    ok = check_secrets()
    ok &= check_conflict_markers()
    skipped: list[str] = []

    if py_touched:
        ok &= step("python format", *UV_PYTHON, "ruff", "format", "--check", ".")
        ok &= step("python lint", *UV_PYTHON, "ruff", "check", ".")
        ok &= step("python types", *UV_PYTHON, "ty", "check")
        if not lint_only:
            if py_full_tests:
                ok &= step("python tests", "uv", "run", "--frozen", "pytest", "-q", cwd=PYTHON)
            if script_tests:
                ok &= step("script tests", *UV_PYTHON, "pytest", "-q", *sorted(script_tests))

    if rust_touched:
        ok &= rust_targeted(args, touched_crates)

    if web_touched and not lint_only:
        right, web_skip = web()
        ok &= right
        if web_skip:
            print(f"{'SKIP' if right else 'FAIL'} {web_skip}", flush=True)
            skipped.append(web_skip)

    if site_touched and not args.no_site:
        right, site_skip = site(lint_only=lint_only)
        ok &= right
        if site_skip:
            print(f"{'SKIP' if right else 'FAIL'} {site_skip}", flush=True)
            skipped.append(site_skip)

    not_checked = f", but NOT CHECKED: {'; '.join(skipped)}" if skipped else ""
    print(f"{'PASSED' if ok else 'FAILED'} in {time.monotonic() - start:.0f}s ({mode_label}{not_checked})")
    print("For full verification, run: uv run --frozen --project interop/python scripts/check.py")
    return 0 if ok else 1


def lint() -> bool:
    """Fast hygiene checks that need no Cargo build (also run on draft PRs)."""
    ok = check_secrets()
    ok &= step("format", "cargo", "fmt", "--check")
    ok &= check_conflict_markers()
    ok &= step("python format", *UV_PYTHON, "ruff", "format", "--check", ".")
    ok &= step("python lint", *UV_PYTHON, "ruff", "check", ".")
    ok &= step("python types", *UV_PYTHON, "ty", "check")
    ok &= step("script tests", *UV_PYTHON, "pytest", "-q", "scripts/test_check_secrets.py", shown=2)
    return ok


def rust_tests(args) -> bool:
    # The receiver gives up on a silent sender after 60 s; 8 s proves the same in less time (debug builds only).
    quick = {} if args.real_timeouts else {"PEERDROP_TEST_SILENCE": "8"}
    nextest = ["nextest", "run", "--locked", "--workspace", "--all-features", "--no-fail-fast"]
    # Busy receivers hold a file half sent while rejecting other offers. On a
    # loaded host this can outlast the quick silence timer. Keep the full deadline.
    excluded = [MULTICAST] if NEEDS_ROOT else []
    if quick:
        excluded.append("binary(=v2_busy)")
    filters = ["-E", f"not ({' | '.join(excluded)})"] if excluded else []
    ok = cargo("rust tests", *nextest, *filters, env=quick, shown=2)
    if quick:
        ok &= cargo("busy receivers", *nextest, "-E", "binary(=v2_busy)", env={"PEERDROP_TEST_SILENCE": "60"}, shown=2)
    if NEEDS_ROOT:
        runner = f"CARGO_TARGET_{platform.machine().replace('arm64', 'aarch64').upper()}_APPLE_DARWIN_RUNNER"
        ok &= cargo("rust multicast test", *nextest, "-E", MULTICAST, env=quick | {runner: "sudo -n -E"}, shown=2)
    return ok


def clippy() -> bool:
    return cargo(
        "clippy", "clippy", "--locked", "--workspace", "--all-features", "--all-targets", "--", "-D", "warnings"
    )


def benches() -> bool:
    # nextest cannot run the benchmarks, which have no test harness.
    return cargo(
        "benchmarks",
        "test",
        "--locked",
        "-p",
        "peerdrop",
        "--bench",
        "recovery",
        "--bench",
        "paging",
        "--bench",
        "ttfb",
        "--bench",
        "windows",
        "--bench",
        "soak",
        "--bench",
        "many",
        "--bench",
        "compress",
        "--bench",
        "pair",
        shown=2,
    )


def python_unit_tests() -> bool:
    # test_lexical.py runs a Go program. On a busy runner, the first build of Go's standard library took longer
    # than a test may, so it comes before them.
    go = shutil.which("go")
    lexical = ROOT / "interop" / "lexical"
    if go and not step("go reader", go, "build", "-o", os.devnull, "frame.go", cwd=lexical, limit=400):
        return False
    # A test that hangs names itself, writes its stack and fails. A hang outside a test ends at the limit.
    hangs = ("-o", "faulthandler_timeout=240", "-o", "faulthandler_exit_on_timeout=true")
    tests = ("uv", "run", "--frozen", "pytest", "-q", "-rsf", "-n", "8", *hangs)
    return step("python tests", *tests, cwd=PYTHON, env={"PEERDROP_CLI": ""}, shown=30, limit=15 * 60)


def cli_and_live(args, *, wait_for=None) -> bool:
    if args.no_live:
        return True
    # A failed build is already printed as FAIL; the live exchange needs both.
    if not (
        cargo("build cli", "build", "--locked", "-p", "peerdrop-cli")
        and cargo(
            "build examples",
            "build",
            "--locked",
            "-p",
            "peerdrop",
            "--example",
            "pair",
            "--example",
            "share",
            "--features",
            "unstable-receive-grants",
        )
        and cargo(
            "build meeting",
            "build",
            "--locked",
            "-p",
            "peerdrop",
            "--features",
            "unstable-rendezvous",
            "--example",
            "meet",
        )
    ):
        return False
    if wait_for is not None:
        wait_for()
    target = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    peer = target / "debug" / ("peerdrop.exe" if os.name == "nt" else "peerdrop")
    # They start this build, so they cannot run beside the other Python tests, which run while it is made.
    tests = [
        f"tests/test_{name}.py"
        for name in (
            "app_contract",
            "command_guide",
            "pair_matrix",
            "rendezvous_relay",
            "sidecar",
            "text_intent",
            "v2_metadata",
            "v2_invitations",
        )
    ]
    ok = step(
        "app and pair tests",
        "uv",
        "run",
        "--frozen",
        "pytest",
        "-q",
        "-rs",
        *tests,
        cwd=PYTHON,
        env={"PEERDROP_CLI": str(peer)},
        shown=10,
    )
    python = ["python"]
    if NEEDS_ROOT:
        python = ["sudo", "-n", str(PYTHON / ".venv" / "bin" / "python")]
    ok &= step("live", "uv", "run", "--frozen", *python, "live_v2.py", "--peer", str(peer), cwd=PYTHON, shown=2)
    return ok and peer.exists()


def rust(args, *, wait_for=None):
    if not clippy():
        return False
    ok = rust_tests(args)
    ok &= benches()
    ok &= cli_and_live(args, wait_for=wait_for)
    return ok


def run_part(part: str, args) -> tuple[bool, list[str]]:
    if part == "lint":
        return lint(), []
    if part == "rust":
        return clippy() and rust_tests(args), []
    if part == "benches":
        return benches(), []
    if part == "python":
        return python_unit_tests(), []
    if part == "live":
        return cli_and_live(args), []
    if part == "browser":
        # browser/test_pairs.py needs target/debug/peerdrop, which full runs build in cli_and_live().
        right, web_skip = web(build_cli=True)
        skipped: list[str] = []
        if web_skip:
            print(f"{'SKIP' if right else 'FAIL'} {web_skip}", flush=True)
            skipped.append(web_skip)
        return right, skipped
    raise ValueError(f"unknown check part: {part!r}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument(
        "--changed",
        nargs="?",
        const="",
        default=None,
        metavar="BASE",
        help="fast mode: check only areas touched since BASE (default: origin/main, falling back to HEAD)",
    )
    parser.add_argument(
        "--only",
        choices=PARTS,
        default=None,
        help="run only one part of the full check (used to run Linux CI jobs side by side)",
    )
    parser.add_argument(
        "--lint-only",
        action="store_true",
        help="with --changed: run secrets, conflict markers, format and lint only (safe for repro-only pre-push)",
    )
    parser.add_argument("--force", action="store_true", help="check even if these files passed before")
    parser.add_argument("--real-timeouts", action="store_true", help="wait out the full 60 s deadline, as CI does")
    parser.add_argument("--no-live", action="store_true", help="skip the live exchange, which needs a LAN address")
    parser.add_argument(
        "--no-site", action="store_true", help="skip the Astro website check (covered by its own CI job)"
    )
    args = parser.parse_args()
    if args.lint_only and args.changed is None:
        parser.error("--lint-only requires --changed")
    if args.only and args.changed is not None:
        parser.error("--only cannot be combined with --changed")

    # Windows gives a redirected stdout the ANSI code page, which cannot print most failure logs.
    sys.stdout.reconfigure(encoding="utf-8")  # ty: ignore[missing-union-attribute]
    if args.changed is not None:
        return run_changed(args)
    if args.only is not None:
        start = time.monotonic()
        ok, skipped = run_part(args.only, args)
        not_checked = f", but NOT CHECKED: {'; '.join(skipped)}" if skipped else ""
        print(f"{'PASSED' if ok else 'FAILED'} in {time.monotonic() - start:.0f}s (part {args.only}{not_checked})")
        return 0 if ok else 1

    tree, clean = git("rev-parse", "HEAD^{tree}"), not git("status", "--porcelain")
    passed = pathlib.Path(git("rev-parse", "--path-format=absolute", "--git-common-dir")) / "peerdrop-checked"
    if clean and not args.force and passed.exists() and tree in passed.read_text().split():
        print(f"ok   these exact files passed before (tree {tree[:12]}); --force checks again")
        return 0

    start = time.monotonic()
    ok = lint()
    with ThreadPoolExecutor() as pool:  # Python needs nothing from the Rust build.
        python = pool.submit(python_unit_tests)
        ok &= rust(args, wait_for=python.result)
        ok &= python.result()
    skipped: list[str] = []
    if not args.no_site:
        right, site_skip = site()
        ok &= right
        if site_skip:
            print(f"{'SKIP' if right else 'FAIL'} {site_skip}", flush=True)
            skipped.append(site_skip)
    # Browsers and their deadlines get the computer for themselves.
    right, web_skip = web()
    ok &= right
    if web_skip:
        print(f"{'SKIP' if right else 'FAIL'} {web_skip}", flush=True)
        skipped.append(web_skip)
    not_checked = f", but NOT CHECKED: {'; '.join(skipped)}" if skipped else ""
    print(f"{'PASSED' if ok else 'FAILED'} in {time.monotonic() - start:.0f}s{not_checked}")
    # Only a full run on files that did not change underneath it counts.
    if (
        ok
        and clean
        and not skipped
        and not args.no_live
        and not args.no_site
        and (tree, "") == (git("rev-parse", "HEAD^{tree}"), git("status", "--porcelain"))
    ):
        with passed.open("a") as file:
            file.write(tree + "\n")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
