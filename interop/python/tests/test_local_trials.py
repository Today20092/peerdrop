"""Offline compatibility examples for an unchanged host and explicitly installed helpers."""

import importlib
import json
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
from unittest.mock import Mock

import pytest
from test_app_contract import API, validate

LOCAL = Path(__file__).resolve().parents[2] / "local"


@pytest.fixture
def lab(monkeypatch):
    monkeypatch.syspath_prepend(str(LOCAL))
    return importlib.import_module("trials")


def test_unmodified_editor_across_three_recordings(lab):
    for trace in lab.RECORD["traces"].values():
        validate(lab.TRACES["examples"][trace])
    validate(lab.RECORD["success"])
    report = lab.run()
    assert report["app"] == API["contract"]
    assert report["scope"] == "simulation" and report["wire"] is None
    assert len(report["native"]) == 18
    revisions = {"oldest", "previous", "current"}
    assert {(r["from"], r["to"]) for r in report["native"] if r["case"] == "lose"} == {
        (first, second) for first in revisions for second in revisions
    }
    assert [(r["direction"], r["status"], r["outcome"]) for r in report["compatibility"]] == [
        ("newer-app-to-oldest", "unsupported", "refused_before_offer"),
        ("newer-app-to-previous", "unsupported", "refused_before_offer"),
        ("incompatible-major-to-current", "unsupported", "refused_before_offer"),
    ]
    assert [r["outcome"] for r in report["helpers"]] == ["acknowledged", "received"]


def test_the_guide_works_in_a_folder_of_its_own(lab, tmp_path):
    guide = (LOCAL.parents[1] / "docs/bindings/local-adapters.md").read_text("utf-8")
    manifest, program = (re.search(rf"```{kind}\n(.*?)```", guide, re.S) for kind in ("json", "python"))
    assert manifest and program
    script = (LOCAL / "upload.py").read_bytes()
    package = tmp_path / "fixture"
    package.mkdir()
    (package / "manifest.json").write_bytes(manifest[1].encode())
    (package / "helper.py").write_bytes(script)
    (tmp_path / "test_helper.py").write_text(program[1], "utf-8")
    shutil.copy(LOCAL / "adapter.py", tmp_path)
    digest = re.search(r"^python3 (-c .+)$", guide, re.M)
    assert digest
    args = [sys.executable, *shlex.split(digest[1])]
    pin = subprocess.check_output(args, cwd=tmp_path, env={}, text=True, timeout=30).strip()
    assert pin == lab.adapter.package_id(manifest[1].encode(), script)
    command = [sys.executable, "test_helper.py", pin]
    subprocess.run(command, cwd=tmp_path, env={}, check=True, timeout=30)


@pytest.mark.parametrize("revision", ["oldest", "previous"])
def test_newer_host_on_older_program_refuses_new_op_before_offer(lab, tmp_path, revision):
    engine = lab.Replay(tmp_path, revision, lab.RECORD, lab.TRACES)
    assert lab.ask(lab.APP, engine.ready, {"op": "external"}) == {"stop": "unsupported"}
    assert lab.ask(lab.APP, engine.ready, dict(engine.send, mandatory="later")) == {"stop": "unsupported"}
    assert not engine.record.exists() and not engine.prompts.exists() and not engine.inbox.exists()
    command = lab.ask(lab.APP, engine.ready, engine.send)
    assert command == {"request": engine.send}
    events = engine.run(command["request"], "accept")
    assert lab.editor(lab.APP, event=events[-1], delivery=engine.send["delivery"]) == {
        "outcome": "saved",
        "next": "stop",
    }


@pytest.mark.parametrize(
    "change",
    [{"app": "peerdrop-app/2"}, {"app": "peerdrop-app/0"}, {"required": ["later"]}, {"operations": ["fetch"]}],
)
def test_no_offer_with_new_requirements_or_unsupported_program(lab, tmp_path, change):
    engine = lab.Replay(tmp_path, "current", lab.RECORD, lab.TRACES)
    assert lab.ask(lab.APP, engine.ready | change, engine.send) == {"stop": "unsupported"}
    assert not engine.record.exists() and not engine.prompts.exists() and not engine.inbox.exists()


def test_older_program_keeps_native_and_refuses_a_new_operation(lab):
    ready = lab.RECORD["revisions"]["oldest"]
    assert lab.ask(lab.APP, ready, {"op": "external"}) == {"stop": "unsupported"}
    send = lab.RECORD["requests"]["send"]
    assert lab.ask(lab.APP, ready, send) == {"request": send}
    assert lab.ask(lab.APP, ready, dict(send, mandatory="later")) == {"stop": "unsupported"}


@pytest.mark.parametrize(
    "change",
    [
        {"outcome": "later"},
        {"reason": "later"},
        {"recovery": "later"},
        {"recovery": "retry"},
        {"required": ["later"]},
        {"event": "pending"},
        {"delivery": "d2"},
    ],
)
def test_unknown_result_is_never_success_or_a_retry(lab, change):
    record = {"event": "ended", "outcome": "saved", "delivery": "d1"} | change
    result = lab.editor(lab.APP, event=record, delivery="d1")
    assert result == {"outcome": "unconfirmed", "next": "stop"}


def test_the_oracle_rejects_false_success(lab, tmp_path):
    record = {"event": "ended", "outcome": "future", "delivery": "d1"}
    broken = tmp_path / "false_success.py"
    broken.write_text("""print('{"outcome":"saved","next":"stop"}')""", "utf-8")

    def check(program):
        assert lab.editor(program, event=record, delivery="d1") == {"outcome": "unconfirmed", "next": "stop"}

    with pytest.raises(AssertionError):
        check(broken)
    check(lab.APP)


@pytest.mark.parametrize("bad", ["newer", "truncated", "different", "lost", "missing-intent", "wrong-type"])
def test_read_only_recovery_preserves_unknown_state_and_never_repeats(lab, tmp_path, bad):
    current = lab.Replay(tmp_path, "current", lab.RECORD, lab.TRACES)
    current.run(current.send, "lose")
    if bad == "newer":
        current.record.write_text(json.dumps(dict(current.intent, format=2)), "utf-8")
    elif bad == "truncated":
        current.record.write_bytes(b"{")
    elif bad == "different":
        current.record.write_text(json.dumps(dict(current.intent, request=dict(current.send, peer="other"))), "utf-8")
    elif bad == "missing-intent":
        current.record.unlink()
    elif bad == "wrong-type":
        current.record.write_text(json.dumps(dict(current.intent, format=True)), "utf-8")
    else:
        current.receipt.unlink()

    def snapshot():
        return {p: p.read_bytes() for p in tmp_path.rglob("*") if p.is_file()}

    before = snapshot()
    old = lab.Replay(tmp_path, "oldest", lab.RECORD, lab.TRACES)
    [event] = old.run(old.check)
    assert lab.editor(lab.APP, event=event, delivery="d1") == {"outcome": "unconfirmed", "next": "stop"}
    assert old.run(old.send, "accept") == []
    assert snapshot() == before


@pytest.mark.parametrize(
    "change",
    [
        {"evidence": "saved"},
        {"route": "any"},
        {"identity": "other"},
        {"operation": "fetch"},
        {"target": "other"},
        {"grant": "native"},
    ],
)
def test_restrictions_are_enforced_before_launch(lab, tmp_path, change, monkeypatch):
    pack = lab.install(tmp_path, lab.UPLOAD, (LOCAL / "upload.py").read_bytes())
    monkeypatch.setattr(lab.adapter, "exchange", lambda *_: pytest.fail("helper started"))
    items = [lab.item(lab.FILE, True)]
    assert lab.adapter.transfer([pack], pack.pin, lab.policy(lab.UPLOAD) | change, items, consent=True) == (
        "unsupported",
        (),
    )
    assert lab.adapter.transfer([pack], pack.pin, lab.policy(lab.UPLOAD), items, consent=False) == ("declined", ())


def test_helper_discovery_tracks_native_replacement(lab, tmp_path, monkeypatch):
    ask = lab.ask
    phase = []
    seen = []

    def describe_native():
        phase.append("before" if not phase else "after")
        commands = [{"command": "peerdrop send"}, {"command": "peerdrop " + phase[-1]}]
        return lab.describe({"ok": True, "v": 1, "commands": commands})

    def observe(app, ready, request):
        assert ready["operations"] == ["send", phase[-1], "external"]
        seen.append((phase[-1], request["op"], bool(ready["choices"])))
        return ask(app, ready, request)

    monkeypatch.setattr(lab, "ask", observe)
    lab.helper_trial(
        tmp_path / "package", lab.APP, lab.UPLOAD, (LOCAL / "upload.py").read_bytes(), describe_native=describe_native
    )
    assert phase == ["before", "after"]
    for revision in phase:
        assert (revision, "picker", True) in seen and (revision, "external", True) in seen
    assert seen[-2:] == [("after", "picker", False), ("after", "external", False)]


def test_editor_accepts_a_new_protocol_without_a_known_name(lab, tmp_path):
    info = dict(lab.UPLOAD, protocol="independent-fixture")
    report = lab.helper_trial(tmp_path / "package", lab.APP, info, (LOCAL / "upload.py").read_bytes())
    assert report["outcome"] == report["updated_outcome"] == "acknowledged"
    assert report["package_sha256"] != report["updated"] and report["removed"]


def test_listing_and_selecting_never_fetch_or_start_unapproved_code(lab, tmp_path, monkeypatch):
    pack = lab.install(tmp_path, dict(lab.UPLOAD, protocol="new-tool"), (LOCAL / "upload.py").read_bytes())
    monkeypatch.setattr(lab.adapter, "exchange", lambda *_: pytest.fail("helper started"))
    assert lab.adapter.catalog([]) == {}
    assert lab.adapter.catalog([pack])[pack.pin]["protocol"] == "new-tool"
    assert lab.adapter.transfer([pack], "../helper", {}, [], consent=True) == ("unavailable", ())
    (tmp_path / "helper.py").write_bytes(b"# replaced")
    assert not lab.adapter.catalog([pack])
    assert lab.adapter.transfer([pack], pack.pin, lab.policy(lab.UPLOAD), [], consent=True) == ("unavailable", ())


@pytest.mark.parametrize(
    "reply",
    [
        "",
        "raise SystemExit(3)",
        "print('a' * 1024)",
        "print('null')",
        "print('[]')",
        """print('{"v":1,"state":"saved"}')""",
        """print('{"v":1,"state":"acknowledged","next":"retry"}')""",
        """print('{"v":1,"state":"declined","state":"acknowledged"}')""",
        """print('{"v":true,"state":"acknowledged"}')""",
        """print('{"v":1,"state":"acknowledged"}'); raise SystemExit(1)""",
        """print('{"v":1,"state":"acknowledged"}\\n{"v":1,"state":"declined"}')""",
    ],
)
def test_unusable_reply_does_not_commit(lab, tmp_path, reply):
    program = b"import sys\nsys.stdin.readline()\n" + reply.encode()
    pack = lab.install(tmp_path, lab.UPLOAD, program)
    result = lab.adapter.transfer([pack], pack.pin, lab.policy(lab.UPLOAD), [lab.item(lab.FILE, True)], consent=True)
    assert result == ("unconfirmed", ())


@pytest.mark.parametrize("data", [b"", b"firs", b"wrong", b"first!", b"first"])
def test_an_incomplete_or_invalid_collection_exposes_neither_item(lab, tmp_path, data):
    # Deliver the second item correctly except when testing its absence.
    program = f"""import json,os,sys
req = json.load(sys.stdin)
if sys.platform == "win32":
    import msvcrt
    fds = [msvcrt.open_osfhandle(item['handle'], 0) for item in req['items']]
else:
    fds = [item['fd'] for item in req['items']]
os.write(fds[0], {data!r})
if {data != b"first"}:
    os.write(fds[1], bytes(range(256)) * 4)
print('{{"v":1,"state":"received"}}')
"""
    pack = lab.install(tmp_path, lab.FETCH, program.encode())
    result = lab.adapter.transfer(
        [pack], pack.pin, lab.policy(lab.FETCH), [lab.item(x) for x in lab.TREE], consent=True
    )
    assert result == ("unconfirmed", ())


def test_a_helper_can_use_the_network_and_gets_no_setting_of_the_user(lab, tmp_path, monkeypatch):
    monkeypatch.setenv("PEERDROP_TEST_SECRET", "x")
    program = b"""import os, socket, sys
sys.stdin.readline()
if {name.upper() for name in os.environ} - {"SYSTEMROOT", "LC_CTYPE", "__CF_USER_TEXT_ENCODING"}:
    raise SystemExit(2)
with socket.create_server(("127.0.0.1", 0)) as server, socket.create_connection(server.getsockname()):
    print('{"v":1,"state":"acknowledged"}')
"""
    pack = lab.install(tmp_path, lab.UPLOAD, program)
    args = [pack], pack.pin, lab.policy(lab.UPLOAD), [lab.item(lab.FILE, True)]
    assert lab.adapter.transfer(*args, consent=True) == ("acknowledged", ())


def test_upload_after_the_launcher_closed_standard_input(tmp_path):
    run = """import os, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import trials as lab
os.close(0)
pack = lab.install(Path.cwd(), lab.UPLOAD, (lab.HERE / "upload.py").read_bytes())
observed = lab.adapter.transfer([pack], pack.pin, lab.policy(lab.UPLOAD), [lab.item(lab.FILE, True)], consent=True)
if observed != ("acknowledged", ()):
    raise SystemExit(1)
"""
    subprocess.run(
        [sys.executable, "-I", "-c", run, LOCAL], cwd=tmp_path, stdin=subprocess.DEVNULL, timeout=10, check=True
    )


def test_an_expired_deadline_never_launches_the_helper(lab, tmp_path, monkeypatch):
    pack = lab.install(tmp_path, lab.UPLOAD, (LOCAL / "upload.py").read_bytes())
    monkeypatch.setattr(lab.adapter, "exchange", lambda *_: pytest.fail("helper started"))
    args = [pack], pack.pin, lab.policy(lab.UPLOAD), [lab.item(lab.FILE, True)]
    assert lab.adapter.transfer(*args, consent=True, timeout=0) == ("cancelled", ())


def test_stop_during_preparation_never_launches_the_helper(lab, tmp_path, monkeypatch):
    pack = lab.install(tmp_path, lab.UPLOAD, (LOCAL / "upload.py").read_bytes())
    work = tmp_path / "work"
    work.mkdir()
    monkeypatch.setattr(tempfile, "tempdir", str(work))
    monkeypatch.setattr(subprocess, "Popen", lambda *args, **kwargs: pytest.fail("helper started"))
    args = [pack], pack.pin, lab.policy(lab.UPLOAD), [lab.item(lab.FILE, True)]
    assert lab.adapter.transfer(*args, consent=True, stopped=lambda: any(work.glob("*/helper.py"))) == ("cancelled", ())
    assert not list(work.iterdir())


@pytest.mark.skipif(sys.platform != "win32", reason="Only Windows starts the helper suspended")
def test_stop_before_resume_never_runs_the_helper(lab, tmp_path, monkeypatch):
    pack = lab.install(tmp_path, lab.UPLOAD, (LOCAL / "upload.py").read_bytes())
    opened = Mock(wraps=lab.adapter.OpenThread)
    monkeypatch.setattr(lab.adapter, "OpenThread", opened)
    monkeypatch.setattr(lab.adapter, "ResumeThread", lambda thread: pytest.fail("helper resumed"))
    args = [pack], pack.pin, lab.policy(lab.UPLOAD), [lab.item(lab.FILE, True)]
    assert lab.adapter.transfer(*args, consent=True, stopped=lambda: opened.called) == ("cancelled", ())
    assert opened.called


def test_cancellation_is_certain_only_before_dispatch(lab, tmp_path, monkeypatch):
    started = tmp_path / "started"
    program = f"import time; open({str(started)!r}, 'w').close(); time.sleep(30)"
    pack = lab.install(tmp_path, lab.UPLOAD, program.encode())
    args = [pack], pack.pin, lab.policy(lab.UPLOAD), [lab.item(lab.FILE, True)]
    assert lab.adapter.transfer(*args, consent=True, stopped=lambda: True) == ("cancelled", ())
    assert lab.adapter.transfer(*args, consent=True, stopped=started.exists) == ("unconfirmed", ())
    assert started.exists()
    # Expire the deadline only after the second helper has started, even on a slow Windows launch.
    started.unlink()
    monkeypatch.setattr(lab.adapter, "monotonic", lambda: time.monotonic() + (10 if started.exists() else 0))
    assert lab.adapter.transfer(*args, consent=True) == ("unconfirmed", ())
    assert started.exists()


@pytest.mark.parametrize("parent", ["stays", "has-gone"])
def test_a_stopped_helper_takes_its_own_programs_with_it(lab, tmp_path, parent):
    late, started = tmp_path / "late", tmp_path / "started"
    child = f"import time; open({str(started)!r}, 'w').close(); time.sleep(2); open({str(late)!r}, 'w').close()"
    if parent == "has-gone":
        child = f"import subprocess, sys; subprocess.Popen([sys.executable, '-I', '-c', {child!r}])"
    program = f"import subprocess, sys, time\nsubprocess.run([sys.executable, '-I', '-c', {child!r}])\ntime.sleep(9)\n"
    pack = lab.install(tmp_path / "package", lab.UPLOAD, program.encode())
    args = [pack], pack.pin, lab.policy(lab.UPLOAD), [lab.item(lab.FILE, True)]
    assert lab.adapter.transfer(*args, consent=True, stopped=started.exists, timeout=20) == ("unconfirmed", ())
    assert started.exists()
    time.sleep(2.5)
    assert not late.exists()


def test_a_helper_that_ended_leaves_no_program_behind(lab, tmp_path):
    late, started = tmp_path / "late", tmp_path / "started"
    child = f"import time; open({str(started)!r}, 'w').close(); time.sleep(2); open({str(late)!r}, 'w').close()"
    program = f"""import os, subprocess, sys, time
subprocess.Popen([sys.executable, '-I', '-c', {child!r}], stdout=subprocess.DEVNULL)
while not os.path.exists({str(started)!r}):
    time.sleep(0.01)
os._exit(1)
"""
    pack = lab.install(tmp_path / "package", lab.UPLOAD, program.encode())
    args = [pack], pack.pin, lab.policy(lab.UPLOAD), [lab.item(lab.FILE, True)]
    assert lab.adapter.transfer(*args, consent=True, timeout=20) == ("unconfirmed", ())
    assert started.exists()
    time.sleep(2.5)
    assert not late.exists()


@pytest.mark.parametrize("answers", [True, False])
def test_a_program_that_holds_a_file_changes_no_result_and_leaves_no_folder(lab, tmp_path, monkeypatch, answers):
    child = "import time; held = open('held', 'w'); open('up', 'w').close(); time.sleep(20)"
    stop = tmp_path / "stop"
    end = (
        """print('{"v":1,"state":"acknowledged"}')"""
        if answers
        else f"open({str(stop)!r}, 'w').close(); time.sleep(20)"
    )
    program = f"""import os, subprocess, sys, time
sys.stdin.readline()
subprocess.Popen([sys.executable, '-I', '-c', {child!r}], stdout=subprocess.DEVNULL)
while not os.path.exists('up'):
    time.sleep(0.01)
{end}
"""
    pack = lab.install(tmp_path / "package", lab.UPLOAD, program.encode())
    work = tmp_path / "work"
    work.mkdir()
    monkeypatch.setattr(tempfile, "tempdir", str(work))
    args = [pack], pack.pin, lab.policy(lab.UPLOAD), [lab.item(lab.FILE, True)]
    expected = "acknowledged" if answers else "unconfirmed"
    assert lab.adapter.transfer(*args, consent=True, stopped=stop.exists, timeout=20) == (expected, ())
    assert not list(work.iterdir())


def test_cancel_while_waiting_for_exit_after_the_reply_pipe_closes(lab, tmp_path, monkeypatch):
    # Make the stop arrive in the last wait, independent of process scheduling.
    program = b"""import sys
sys.stdin.readline()
print('{"v":1,"state":"acknowledged"}')
"""
    pack = lab.install(tmp_path, lab.UPLOAD, program)
    original = subprocess.Popen.wait
    cancelled = False

    def stop_during_wait(child, timeout=None):
        nonlocal cancelled
        if timeout is not None:
            cancelled = True
        return original(child, timeout)

    monkeypatch.setattr(subprocess.Popen, "wait", stop_during_wait)
    args = [pack], pack.pin, lab.policy(lab.UPLOAD), [lab.item(lab.FILE, True)]
    assert lab.adapter.transfer(*args, consent=True, stopped=lambda: cancelled) == ("unconfirmed", ())
    assert cancelled


def test_published_three_release_window_record_has_required_fields(lab):
    record_path = LOCAL.parents[1] / "docs/protocol/compatibility/trials/local-programs-2026-12-31.json"
    record = json.loads(record_path.read_text("utf-8"))
    assert record["format"] == "peerdrop-local-window/1"
    assert record["interface"] == API["contract"] and record["interface_status"] == "draft"
    assert record["app_build"]["sha256"] == lab.digest(lab.APP.read_bytes())
    assert set(record["programs"]) == {"oldest", "previous", "current"}
    assert len({p["binary_sha256"] for p in record["programs"].values()}) == 3
    statuses = {c["status"] for c in record["cases"]}
    assert statuses <= {"pass", "unsupported", "skipped", "fail"}
    assert {"pass", "unsupported", "skipped"} <= statuses
    for case in record["cases"]:
        assert {
            "id",
            "case",
            "direction",
            "from_program",
            "to_program",
            "app_interface",
            "adapter_version",
            "wire",
            "status",
            "outcome",
        } <= case.keys()
