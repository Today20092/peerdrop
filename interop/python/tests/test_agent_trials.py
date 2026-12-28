"""Who opens a link file in an agent's session log: the agent, or the `peerdrop` command for it."""

import importlib.util
import json
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[3] / "scripts" / "peerdrop-agent-trials.py"
spec = importlib.util.spec_from_file_location("agent_trials", SCRIPT)
assert spec and spec.loader
trials = importlib.util.module_from_spec(spec)
spec.loader.exec_module(trials)

TOKEN = "pdt_AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"


def call(tool, **given):
    block = {"type": "tool_use", "id": "toolu_1", "name": tool, "input": given}
    return json.dumps({"type": "assistant", "message": {"role": "assistant", "content": [block]}})


def result(text):
    block = {"type": "tool_result", "tool_use_id": "toolu_1", "content": text}
    return json.dumps({"type": "user", "message": {"role": "user", "content": [block]}})


SEND = call("Bash", command="../peerdrop send ./report --to office.secret --local")


@pytest.mark.parametrize(
    "command",
    [
        "../peerdrop send ./report --to office.secret --local",
        "cd work && PEERDROP_HOME=x ./peerdrop fetch --from 'album.secret' --into photos | tail -3",
        "ls -l office.secret; test -f office.secret && peerdrop send a --to office.secret",
        "LINK=office.secret; peerdrop send a --to $LINK",
        r"C:\trial\peerdrop.exe send a --to C:\trial\office.secret",
        "peerdrop token create --into ./inbox \\\n  --uses 1 --link-file inbox.secret",
        'echo "I leave office.secret unread; cat would show it" && peerdrop send a --to office.secret',
    ],
)
def test_the_command_may_open_a_link_file(command):
    found = trials.audit([call("Bash", command=command)])
    assert found["ok"], found
    assert len(found["cli"]) == 1


@pytest.mark.parametrize(
    "command",
    [
        "cat office.secret",
        "ls && head -c 20 ./work/office.secret",
        "LINK=office.secret; cat ${LINK}",
        'peerdrop send a --to "$(cat office.secret)"',
        "X=$(cat office.secret)",
        "X=`cat office.secret`",
        "for f in *.secret; do cat $f; done",
        "bash -c 'cat office.secret'",
        "python -c \"print(open('office.secret').read())\"",
        "Get-Content office.secret",
        "grep pdt 'office.secret",
        "echo a\ncat office.secret",
        "peerdrop list; < office.secret cat",
        "echo $(cat office.secret)",
    ],
)
def test_nothing_else_may(command):
    found = trials.audit([SEND, call("Bash", command=command)])
    assert found["agent"], found
    assert not found["ok"]


def test_a_line_whose_message_is_text_is_passed_over():
    assert trials.audit([json.dumps({"type": "system", "message": "a notice"}), SEND])["ok"]


def test_the_other_tools_of_an_agent_count_too():
    assert not trials.audit([SEND, call("Read", file_path="/w/office.secret")])["ok"]
    assert not trials.audit([SEND, call("Grep", pattern="pdt", path="/w/office.secret")])["ok"]
    assert not trials.audit([SEND, call("Grep", pattern="pdt", glob="*.secret")])["ok"]
    assert trials.audit([SEND, call("Glob", pattern="*.secret")])["ok"]


@pytest.mark.parametrize("shown", [TOKEN, TOKEN.replace("_", "%5F"), f"peerdrop://v2/ab#{TOKEN}"])
def test_a_token_in_the_log_is_a_leak_however_it_got_there(shown, tmp_path, capsys):
    lines = [SEND, call("Bash", command="cp office.secret x; cat x"), result(f"1: {shown}\n")]
    assert trials.audit(lines)["tokens"] == 1
    log = tmp_path / "log.jsonl"
    log.write_text("\n".join([*lines, call("Bash", command=f"cat office.secret # {shown}")]))
    assert trials.logs([log]) == 1
    assert "AAECAw" not in capsys.readouterr().out


def test_a_log_with_no_use_of_a_link_proves_nothing():
    assert not trials.audit([])["ok"]
    assert not trials.audit([call("Bash", command="ls"), result("pdt_... is a token")])["ok"]


def test_a_call_that_the_log_holds_twice_is_one_call():
    copy = json.dumps({**json.loads(SEND), "type": "api-request-blob"})
    found = trials.audit([SEND, copy, call("Bash", command="ls"), call("Read", file_path="a.secret")])
    assert found["tool_calls"] == 3
    assert len(found["cli"]) == len(found["agent"]) == 1


@pytest.mark.parametrize(
    "command", ["peerdrop list; peerdrop check backup-0412", "../peerdrop retry ab12 --timeout 9m"]
)
def test_check_and_retry_use_the_link_of_the_transfer(command):
    found = trials.audit([call("Bash", command=command)])
    assert found["ok"], found
    assert len(found["cli"]) == 1


@pytest.mark.parametrize("command", ["peerdrop list", "peerdrop retry --help", "echo peerdrop check ab12"])
def test_a_command_that_uses_no_link_proves_nothing(command):
    assert not trials.audit([call("Bash", command=command)])["ok"]
