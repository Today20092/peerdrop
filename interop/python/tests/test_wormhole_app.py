"""Offline checks for the small Wormhole app example, using a fake peerdrop program."""

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
APP = ROOT / "interop/python/examples/wormhole_app.py"
FAKE = r"""
import json, os, sys, time
args = sys.argv[1:]
log = os.environ.get("FAKE_LOG")
def note(**fields):
    if log:
        with open(log, "a", encoding="utf-8") as file:
            file.write(json.dumps({"args": args, **fields}) + "\n")
def reply(obj, code=0):
    print(json.dumps(obj), flush=True)
    raise SystemExit(code)
if args[:2] == ["describe", "--brief"] and args[2:] == ["wormhole"]:
    note(command="describe")
    if os.environ.get("FAKE_SUPPORTED", "1") != "1":
        reply({"v": 1, "ok": False, "reason": "usage", "message": "there is no command wormhole"}, 2)
    reply({"v": 1, "ok": True, "commands": [
        {"command": "peerdrop wormhole send"}, {"command": "peerdrop wormhole receive"},
    ]})
if os.environ.get("FAKE_SUPPORTED", "1") != "1":
    raise SystemExit("the app started a command without checking support")
if args[:2] == ["wormhole", "send"]:
    note(command="send")
    print(json.dumps({"v": 1, "ok": True, "event": "code", "code": "7-test-code"}), flush=True)
    if os.environ.get("FAKE_STALL") == "1":
        try:
            time.sleep(60)
        except KeyboardInterrupt:
            raise SystemExit(130)
    reply({"v": 1, "ok": True, "event": "ended", "state": "acknowledged"})
if args[:2] == ["wormhole", "receive"]:
    code = sys.stdin.readline().strip()
    note(command="receive", code=code)
    if os.environ.get("FAKE_STALL") == "1":
        try:
            time.sleep(60)
        except KeyboardInterrupt:
            raise SystemExit(130)
    if code == "7-wrong-words":
        reply({"v": 1, "ok": False, "reason": "code_wrong", "message": "that code is wrong or was used"}, 3)
    if code.startswith("7-part-"):
        reason = code.removeprefix("7-part-")
        reply({"v": 1, "ok": False, "reason": reason, "saved": ["/tmp/inbox/a.txt"], "dropped": {"saved": 2}}, 7)
    reply({"v": 1, "ok": True, "state": "arrived", "saved": ["/tmp/inbox/a.txt"]})
raise SystemExit("unexpected arguments")
"""


def snapshot(folder):
    return sorted(
        (p.relative_to(folder).as_posix(), "dir" if p.is_dir() else p.read_bytes().hex()) for p in folder.rglob("*")
    )


def fake(tmp_path):
    path = tmp_path / "fake_peerdrop.py"
    path.write_text(FAKE, "utf-8")
    return str(path)


def run(tmp_path, args, input_text=None, **extra):
    log = tmp_path / "log.jsonl"
    log.unlink(missing_ok=True)
    env = dict(os.environ, PEERDROP_HOME=str(tmp_path / "home"), FAKE_LOG=str(log), **extra)
    command = [
        sys.executable,
        str(APP),
        "--peerdrop",
        fake(tmp_path),
        "--server",
        "ws://127.0.0.1:4000/v1",
        "--relay",
        "127.0.0.1:4001",
        "--timeout",
        "10s",
        *args,
    ]
    if input_text is None:
        done = subprocess.run(command, stdin=subprocess.DEVNULL, env=env, capture_output=True, text=True, timeout=20)
    else:
        done = subprocess.run(command, input=input_text, env=env, capture_output=True, text=True, timeout=20)
    lines = [json.loads(line) for line in log.read_text("utf-8").splitlines()] if log.exists() else []
    return done, lines


def test_refuses_a_peerdrop_without_wormhole_and_leaves_state_alone(tmp_path):
    (tmp_path / "home").mkdir()
    (tmp_path / "home/keep.txt").write_text("keep", "utf-8")
    dest = tmp_path / "dest"
    dest.mkdir()
    (dest / "keep.txt").write_text("dest", "utf-8")
    source = tmp_path / "source.bin"
    source.write_bytes(b"sample")
    home, before_dest = snapshot(tmp_path / "home"), snapshot(dest)
    send, calls = run(tmp_path, ["send", str(source)], FAKE_SUPPORTED="0")
    assert send.returncode == 2 and "refused:" in send.stderr and "Nothing was started" in send.stderr
    assert send.stdout == "" and snapshot(tmp_path / "home") == home
    newinbox = tmp_path / "newinbox"
    recv, more = run(tmp_path, ["receive", "--into", str(newinbox)], input_text="1-wrong-code\n", FAKE_SUPPORTED="0")
    assert recv.returncode == 2 and recv.stdout == "" and "refused:" in recv.stderr
    assert not newinbox.exists() and snapshot(dest) == before_dest and snapshot(tmp_path / "home") == home
    assert [call["command"] for call in calls + more] == ["describe", "describe"]


def test_send_shows_the_code_and_says_what_was_confirmed(tmp_path):
    (tmp_path / "home").mkdir()
    source = tmp_path / "source.bin"
    source.write_bytes(b"sample")
    done, calls = run(tmp_path, ["send", str(source)])
    assert done.returncode == 0
    assert done.stdout.splitlines()[0] == "Code: 7-test-code"
    assert "confirmed:" in done.stdout and "not a PeerDrop receipt" in done.stdout
    assert calls[-1]["command"] == "send" and str(source) in calls[-1]["args"]


def test_receive_takes_the_code_from_its_input(tmp_path):
    (tmp_path / "home").mkdir()
    into = tmp_path / "inbox"
    done, calls = run(tmp_path, ["receive", "--into", str(into)], input_text="7-test-code\n")
    assert done.returncode == 0
    assert done.stdout.splitlines()[0] == "Enter the code:"
    assert "confirmed: checked and saved in /tmp/inbox/a.txt" in done.stdout
    assert "7-test-code" not in done.stdout and "7-test-code" not in done.stderr
    receive = calls[-1]
    assert receive["code"] == "7-test-code"
    assert "--code" in receive["args"] and receive["args"][receive["args"].index("--code") + 1] == "-"
    assert "7-test-code" not in receive["args"]


def test_wrong_code_is_refused(tmp_path):
    (tmp_path / "home").mkdir()
    done, calls = run(tmp_path, ["receive", "--into", str(tmp_path / "inbox")], input_text="7-wrong-words\n")
    assert done.returncode == 3 and "refused: that code is wrong" in done.stdout
    assert calls[-1]["code"] == "7-wrong-words"


@pytest.mark.parametrize("reason", ["cancelled", "timeout", "items_failed"])
def test_a_receive_that_stops_partway_names_what_was_saved(tmp_path, reason):
    done, _ = run(tmp_path, ["receive", "--into", str(tmp_path / "inbox")], input_text=f"7-part-{reason}\n")
    assert done.returncode == 7 and "nothing was published" not in done.stdout
    assert f"not complete ({reason})" in done.stdout and "saved: /tmp/inbox/a.txt and 2 more" in done.stdout


def test_cancel_stops_a_running_send_and_says_it_is_not_confirmed(tmp_path):
    (tmp_path / "home").mkdir()
    source = tmp_path / "source.bin"
    source.write_bytes(b"sample")
    env = dict(os.environ, PEERDROP_HOME=str(tmp_path / "home"), FAKE_LOG=str(tmp_path / "log.jsonl"), FAKE_STALL="1")
    with subprocess.Popen(
        [
            sys.executable,
            str(APP),
            "--peerdrop",
            fake(tmp_path),
            "--server",
            "ws://127.0.0.1:4000/v1",
            "--relay",
            "127.0.0.1:4001",
            "send",
            str(source),
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
    ) as process:
        assert process.stdout is not None and process.stdin is not None
        first = process.stdout.readline()
        assert first == "Code: 7-test-code\n"
        process.stdin.write("cancel\n")
        process.stdin.flush()
        process.stdin.close()
        process.wait(15)
        out = process.stdout.read()
        assert process.returncode not in (0, None)
        assert "not confirmed" in out and "stopped here" in out
