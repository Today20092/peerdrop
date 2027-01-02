"""scripts/check.py when a build fails: ticket 7 of docs/audits/2026-12-15-peerdrop.md."""

import asyncio
import importlib.util
import os
import re
import sys
import types
import weakref
from pathlib import Path

import pytest
from conftest import waiting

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


@pytest.mark.parametrize(
    ("error", "ci", "passed", "skipped"),
    [
        (b"", False, True, False),
        (b"Executable doesn't exist", False, True, True),
        (b"Executable doesn't exist", True, False, True),
        (b"browser crashed", False, False, False),
    ],
)
def test_browser_check_uses_the_headless_shell(monkeypatch, error, ci, passed, skipped):
    ran = steps(monkeypatch, None)
    monkeypatch.setattr(check, "wasm_tools", lambda: ({}, None))
    monkeypatch.setenv("CI", "true" if ci else "")
    # A working headless shell needs no full browser at Chromium's executable_path.
    probe = types.SimpleNamespace(returncode=int(bool(error)), stdout="", stderr=error)
    monkeypatch.setattr(check.subprocess, "run", lambda *args, **kwargs: probe)
    ok, missing = check.web()
    assert ok is passed and bool(missing) is skipped
    assert ("browser tests" in ran) == (not error)


def test_a_panic_on_purpose_does_not_hide_the_one_that_failed_the_test():
    wanted = [line for n in range(30) for line in (f"thread 'w' ({n}) panicked at common.rs:1:", "as the test wants")]
    failed = [
        "thread 'w' (7) panicked at test.rs:2:",
        "this is why",
        "thread 'w' (8) panicked at folder.rs:3:",
        "cancelled",
    ]
    told = check.told([*wanted, *failed, *["    PASS [   0.1s] other"] * 100])
    assert "this is why" in told and len(told) < 90


def test_skipped_tests_do_not_hide_why_one_failed():
    end = [*["SKIPPED [1] test_y.py:3: no LAN"] * 100, "FAILED test_x.py::test_x", "1 failed, 100 skipped"]
    assert check.told(["E   this is why", *end]) == ["E   this is why", *end[-2:]]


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


def test_rust_targeted_keeps_busy_deadline_for_core_not_cli_only(monkeypatch):
    calls = {}

    def record(name, *args, **kwargs):
        calls[name] = args, kwargs.get("env")
        return True

    monkeypatch.setattr(check, "step", record)
    monkeypatch.setattr(check, "NEEDS_ROOT", False)
    args = types.SimpleNamespace(real_timeouts=False, lint_only=False)

    assert check.rust_targeted(args, ["peerdrop"])
    assert calls["rust tests"][0][-1] == "not (binary(=v2_busy))"
    assert calls["busy receivers"][0][-1] == "binary(=v2_busy)"
    assert calls["busy receivers"][1]["PEERDROP_TEST_SILENCE"] == "60"

    calls.clear()
    assert check.rust_targeted(args, ["peerdrop-cli"])
    assert "busy receivers" not in calls
    assert "-E" not in calls["rust tests"][0]


def test_changed_maps_protocol_docs_cli_docs_and_core_dependents(monkeypatch):
    def stub_run(files, *, lint_only=False):
        ran = []
        rust_crates = []
        monkeypatch.setattr(check, "changed_files", lambda base: ("origin/main", files))
        monkeypatch.setattr(check, "check_secrets", lambda: ran.append("secrets") or True)
        monkeypatch.setattr(check, "check_conflict_markers", lambda: ran.append("conflicts") or True)
        monkeypatch.setattr(check, "step", lambda name, *cmd, **kw: ran.append(name) or True)
        monkeypatch.setattr(
            check, "rust_targeted", lambda a, crates: rust_crates.append(list(crates)) or ran.append("rust") or True
        )
        monkeypatch.setattr(check, "site", lambda *, lint_only=False: (ran.append("site") or True, None))
        monkeypatch.setattr(check, "web", lambda: (ran.append("web") or True, None))
        args = types.SimpleNamespace(changed="", real_timeouts=False, no_site=False, lint_only=lint_only)
        assert check.run_changed(args) == 0
        return ran, rust_crates

    # Protocol schema/spec changes run Python full tests + workspace Rust + site.
    ran, crates = stub_run(["docs/protocol/schema/peerdrop-v2.schema.json"])
    assert "python tests" in ran and "rust" in ran and "site" in ran
    assert crates == [[]]

    # AGENTS.md / docs/commands.md run peerdrop-cli doc tests.
    ran, crates = stub_run(["AGENTS.md"])
    assert "rust" in ran and crates == [["peerdrop-cli"]]

    # Every changed crate is checked, not only some of them.
    _, crates = stub_run(["crates/peerdrop-cli/src/main.rs", "crates/peerdrop-wormhole/src/lib.rs"])
    assert crates == [["peerdrop-cli", "peerdrop-wormhole"]]

    # Core crate and clippy config changes check the whole workspace.
    ran, crates = stub_run(["crates/peerdrop/src/lib.rs"])
    assert crates == [[]]
    ran, crates = stub_run(["clippy.toml"])
    assert "rust" in ran and crates == [[]]

    # Script and web asset edits run Python tests (test_perf.py, test_check.py, test_web_page.py).
    ran, _ = stub_run(["scripts/perf.py"])
    assert "python tests" in ran
    ran, _ = stub_run(["interop/web/receive.html"])
    assert "python tests" in ran

    # --lint-only skips tests (so pre-push allows repro-only draft PRs).
    ran, crates = stub_run(["interop/python/tests/test_x.py"], lint_only=True)
    assert "python format" in ran and "python tests" not in ran


def test_a_changed_crate_brings_the_crates_that_use_it(tmp_path):
    (tmp_path / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/a", "crates/a-b", "crates/c"]\n')
    for name, uses in (("a", ""), ("a-b", ""), ("c", 'a-b = { path = "../a-b" }\n')):
        (tmp_path / "crates" / name).mkdir(parents=True)
        (tmp_path / "crates" / name / "Cargo.toml").write_text(f'[package]\nname = "{name}"\n\n[dependencies]\n{uses}')
    assert check.changed_crates(["crates/a-b/src/lib.rs"], tmp_path) == ["a-b", "c"]
    assert check.changed_crates(["crates/a/src/lib.rs"], tmp_path) == ["a"]
    assert check.changed_crates(["docs/x.md"], tmp_path) == []


def _parse_workflow_jobs(workflow_text: str) -> dict[str, str]:
    """Splits a GitHub Actions workflow's `jobs:` section into `{job_id: body}` without PyYAML."""
    match = re.search(r"^jobs:\n", workflow_text, re.M)
    assert match, "workflow has no jobs: section"
    tail = workflow_text[match.end() :]
    headers = list(re.finditer(r"^  ([a-z0-9][a-z0-9_-]*):\n", tail, re.M))
    jobs: dict[str, str] = {}
    for index, header in enumerate(headers):
        end = headers[index + 1].start() if index + 1 < len(headers) else len(tail)
        jobs[header.group(1)] = tail[header.end() : end]
    return jobs


def _workflow_only_parts(jobs: dict[str, str]) -> set[str]:
    """Every `--only <part>` invoked on `scripts/check.py` by a Linux job in check.yml."""
    parts: set[str] = set()
    for body in jobs.values():
        for match in re.finditer(r"scripts/check\.py[^\n]*--only\s+([a-z0-9_-]+)", body):
            parts.add(match.group(1))
    return parts


def test_every_check_part_is_run_by_a_ci_job_and_unknown_parts_fail():
    workflow = (ROOT / ".github" / "workflows" / "check.yml").read_text(encoding="utf-8")
    # Every part in check.PARTS must be run by at least one job in check.yml, and vice versa.
    assert _workflow_only_parts(_parse_workflow_jobs(workflow)) == set(check.PARTS)


def test_ci_ok_gates_every_job_and_triggers_on_ready_for_review():
    workflow = (ROOT / ".github" / "workflows" / "check.yml").read_text(encoding="utf-8")
    assert re.search(r"pull_request:\n\s+types:[^\n]*ready_for_review", workflow)

    jobs = _parse_workflow_jobs(workflow)
    assert "ci-ok" in jobs
    ci_ok = jobs["ci-ok"]

    needs_match = re.search(r"^    needs:\n((?:      - [a-z0-9_-]+\n)+)", ci_ok, re.M)
    assert needs_match, "ci-ok must list its needs"
    needs = set(re.findall(r"- ([a-z0-9_-]+)", needs_match.group(1)))
    expected = set(jobs) - {"ci-ok"}
    assert needs == expected

    # Every needed job's result must also be read into ci-ok's env block, and looked at in one of the
    # first two loops, which run for every event.
    loops = re.findall(r"for (?:req|opt) in ([^;]+);", ci_ok)
    looked_at = " ".join(loops).split()
    for job in expected:
        name = job.upper().replace("-", "_")
        assert f"{name}: ${{{{ needs.{job}.result }}}}" in ci_ok, f"ci-ok does not read needs.{job}.result"
        assert name in looked_at, f"ci-ok ignores a failed {job}"


def test_a_fork_never_reuses_base_reports_from_the_cache():
    workflow = (ROOT / ".github" / "workflows" / "check.yml").read_text(encoding="utf-8")
    base = _parse_workflow_jobs(workflow)["compatibility-base"]
    # A fork's pull request could have planted them with an earlier push: its own cache is read before main's.
    trusted = "github.event_name == 'push' || github.event.pull_request.head.repo.full_name == github.repository"
    assert f"- id: base-cache\n        if: {trusted}\n        uses: actions/cache@" in base
    assert base.count("actions/cache") == 1


def test_check_python_installs_chromium_for_browser_backed_unit_tests():
    workflow = (ROOT / ".github" / "workflows" / "check.yml").read_text(encoding="utf-8")
    py_job = _parse_workflow_jobs(workflow)["check-python"]
    assert "playwright install --with-deps chromium" in py_job


@pytest.mark.parametrize("ci", ["", "true"])
def test_missing_chromium_fails_in_ci_for_rtc_and_web_page(monkeypatch, ci):
    import test_rtc
    import test_web_page

    monkeypatch.setenv("CI", ci)
    err = test_rtc.PlaywrightError("Executable doesn't exist; please run playwright install")

    class MissingAsync:
        async def __aenter__(self):
            async def launch(**_):
                raise err

            return types.SimpleNamespace(chromium=types.SimpleNamespace(launch=launch))

        async def __aexit__(self, *_):
            return False

    class MissingSync:
        def __enter__(self):
            def launch(**_):
                raise err

            return types.SimpleNamespace(chromium=types.SimpleNamespace(launch=launch))

        def __exit__(self, *_):
            return False

    monkeypatch.setattr(test_rtc, "async_playwright", MissingAsync)
    monkeypatch.setattr(test_web_page, "sync_playwright", MissingSync)

    async def noop(*_):
        pass

    expected = test_rtc.PlaywrightError if ci else pytest.skip.Exception
    with pytest.raises(expected):
        test_rtc.in_browser(noop)
    with pytest.raises(expected):
        test_web_page.test_a_page_opens_the_link_in_its_fragment()


def test_routes_workflow_cancels_superseded_pr_runs_and_triggers_on_ready():
    routes = (ROOT / ".github" / "workflows" / "routes.yml").read_text(encoding="utf-8")
    assert re.search(r"^concurrency:\n", routes, re.M)
    assert "cancel-in-progress:" in routes
    assert "ready_for_review" in routes


def test_only_runs_single_part_and_plain_check_covers_every_part(monkeypatch, tmp_path, capsys):
    peer = tmp_path / "debug" / ("peerdrop.exe" if check.os.name == "nt" else "peerdrop")
    peer.parent.mkdir(parents=True)
    peer.write_text("", encoding="utf-8")
    monkeypatch.setenv("CARGO_TARGET_DIR", str(tmp_path))

    part_steps: dict[str, list[str]] = {}
    for part in check.PARTS:
        ran = steps(monkeypatch, None)
        monkeypatch.setattr(check, "check_conflict_markers", lambda ran=ran: ran.append("conflicts") or True)
        monkeypatch.setattr(check, "wasm_tools", lambda: ({}, None))
        probe = types.SimpleNamespace(returncode=0, stdout="", stderr=b"")
        monkeypatch.setattr(check.subprocess, "run", lambda *a, **kw: probe)
        monkeypatch.setattr("sys.argv", ["check.py", "--only", part, "--real-timeouts"])
        assert check.main() == 0
        out = capsys.readouterr().out.splitlines()[-1]
        assert f"(part {part})" in out
        assert ran, f"--only {part} ran no steps"
        part_steps[part] = ran

    # Plain `scripts/check.py --no-site --force --real-timeouts` runs every step from every part.
    all_ran = steps(monkeypatch, None)
    monkeypatch.setattr(check, "check_conflict_markers", lambda: all_ran.append("conflicts") or True)
    monkeypatch.setattr(check, "wasm_tools", lambda: ({}, None))
    probe = types.SimpleNamespace(returncode=0, stdout="", stderr=b"")
    monkeypatch.setattr(check.subprocess, "run", lambda *a, **kw: probe)
    monkeypatch.setattr(check, "git", lambda *args: "dirty" if args[0] == "status" else "tree")
    monkeypatch.setattr("sys.argv", ["check.py", "--no-site", "--force", "--real-timeouts"])
    assert check.main() == 0

    union_of_parts = {name for names in part_steps.values() for name in names}
    assert union_of_parts == set(all_ran)
    # browser/test_pairs.py skips without target/debug/peerdrop; --only browser must build it.
    assert "build cli" in part_steps["browser"]


def test_only_cannot_combine_with_changed(monkeypatch):
    monkeypatch.setattr("sys.argv", ["check.py", "--only", "lint", "--changed"])
    with pytest.raises(SystemExit) as exc:
        check.main()
    assert exc.value.code == 2


def test_a_step_that_hangs_ends_at_its_limit_and_shows_where_it_was(capsys):
    program = "import subprocess, sys, time\ndef waits(): time.sleep(60)\n"
    child = f"{program}waits()"
    parent = f"{program}subprocess.Popen([sys.executable, '-X', 'faulthandler', '-c', {child!r}])\nwaits()"
    assert not check.step("hangs", sys.executable, "-X", "faulthandler", "-c", parent, limit=2)
    shown = capsys.readouterr().out
    assert shown.startswith("FAIL hangs")
    if os.name == "posix":
        assert shown.count("in waits") == 2  # what it started is stopped too


def test_a_hang_shows_the_lines_of_a_library_but_not_of_pytest():
    library, runner = (
        '  File "/x/site-packages/iroh/iroh_ffi.py", line 3928',
        '  File "/x/site-packages/_pytest/python.py", line 1',
    )
    assert check.told(["....", "HANG in test_x", library, runner]) == ["HANG in test_x", library]


def test_a_hang_says_where_each_task_waits():
    async def stuck():
        await asyncio.Event().wait()

    async def main():
        async with asyncio.TaskGroup() as group:
            task = group.create_task(stuck(), name="reader")
            await asyncio.sleep(0)
            told = waiting("test_x")
            task.cancel()
        return told

    gone = weakref.proxy(lambda: None)  # a dead one must not end the search
    told = asyncio.run(main())
    del gone
    assert "HANG in test_x" in told
    assert re.search(r"reader waits in\n.*test_check\.py.* in stuck\n.*locks\.py.* in wait\n", told)
