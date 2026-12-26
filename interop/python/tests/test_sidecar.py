"""Exercise the child as a process, through its two pipes. No conformance adapter or installed service."""

import asyncio
import json
import os
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest
import sidecar_host as host
from test_app_contract import API, EXAMPLES, validate

PROGRAM = Path(host.__file__).with_name("sidecar.py")
HELLO = b'{"op":"hello","v":1}\n'


@pytest.mark.parametrize(
    "first",
    [
        {"event": "ended", "job": "j1", "outcome": "saved"},
        {"event": "accepted", "job": "j1", "prompt": "old", "selected": ["a"]},
        {"event": "accepted", "job": "j2", "prompt": "question", "selected": ["a"]},
        {"event": "accepted", "job": "j1", "prompt": "question", "selected": ["other"]},
    ],
)
def test_no_host_success_from_an_unrelated_or_missing_decision(first):
    async def check():
        stdout = asyncio.StreamReader()
        stdout.feed_data(json.dumps(first).encode() + b"\n")
        stdout.feed_data(b'{"event":"committed","job":"j1","item":"a"}\n')
        stdout.feed_data(b'{"event":"ended","job":"j1","outcome":"saved"}\n')
        stdout.feed_eof()
        with pytest.raises(ValueError):
            await host.replies(SimpleNamespace(stdout=stdout), "accept", "question")

    asyncio.run(check())


@pytest.fixture
def env(built_cli, tmp_path):
    return os.environ | {
        "PEERDROP_CLI": str(built_cli),
        "PEERDROP_HOME": str(tmp_path / "unused"),
        "TEMP": str(tmp_path),
        "TMP": str(tmp_path),
        "TMPDIR": str(tmp_path),
    }


@pytest.mark.parametrize("choice", ["accept", "decline", "cancel"])
def test_sidecar_demo(env, choice, tmp_path):
    trace = asyncio.run(host.demo(choice, env))
    validate(trace)
    assert sum(e["event"] == "ended" for e in trace) == 1
    assert len(json.dumps(trace)) < host.MAX_FRAME
    assert not list(tmp_path.iterdir())
    if choice == "accept":
        assert trace[2]["prompt"] == trace[1]["prompt"]
        assert [e["event"] for e in trace[2:]] == ["accepted", "committed", "ended"]
    if choice == "decline":
        assert trace[-1]["prompt"] == trace[1]["prompt"]
        assert trace[-1]["reason"] == EXAMPLES["refused"][-1]["reason"]


@pytest.mark.parametrize(
    "bad_input",
    [
        b'{"op":"hello","v":false}\n',
        b'{"op":"hello","v":2}\n',
        b'{"op":"hello","v":1,"v":2}\n',
        b'{"secret":"private-example"}\n',
        b'{"v":1,"op":"hello"}',
        b"\xff\n",
        b" " * host.MAX_FRAME + HELLO,
        HELLO + b'{"op":"send_sample","job":"j1","path":"private-example"}\n',
    ],
)
def test_bad_frame_fails_without_echo(bad_input):
    result = subprocess.run([sys.executable, PROGRAM], input=bad_input, capture_output=True, timeout=10)
    assert result.returncode == 2
    assert b"private-example" not in result.stdout + result.stderr
    assert result.stderr.strip() in (b"", b"invalid_request")
    frames = [json.loads(line) for line in result.stdout.splitlines()]
    assert all(m["event"] in {"error", "ready"} for m in frames)
    if frames and frames[0]["event"] == "error":
        assert frames[0]["reason"] == "unsupported_version"


@pytest.mark.parametrize("case", ["wrong-job", "wrong-prompt", "second-job", "shutdown", "disconnect", "duplicate"])
def test_only_one_pending_question_and_one_outcome(env, case, tmp_path):
    async def check():
        async with host.child(env) as process:
            first, question = await host.start(process)
            assert first["job"] == question["job"] and question["event"] in API["events"]
            reply = {"op": "consent", "job": "j1", "prompt": question["prompt"], "accept": True}
            if case == "disconnect":
                process.stdin.close()
            elif case == "shutdown":
                await host.write(process, op="shutdown")
            elif case == "second-job":
                await host.write(process, op="send_sample", job="j2")
            elif case == "duplicate":
                await host.write(process, **reply)
                await host.write(process, **reply)
            else:
                reply["job" if case == "wrong-job" else "prompt"] = "expired"
                await host.write(process, **reply)
            # Do not consume any output until the child exits.
            code = await process.wait()
            lines = (await process.stdout.read()).splitlines()
            assert all(len(line) < host.MAX_FRAME for line in lines)
            tail = [json.loads(line) for line in lines]
            if case == "shutdown":
                assert tail.pop() == {"event": "stopped"}
            validate([first, question, *tail])
            assert sum(m["event"] == "ended" for m in tail) == 1
            errors = (await process.stderr.read()).strip()
            if case in {"disconnect", "shutdown"}:
                assert code == 0 and not errors and tail[-1]["outcome"] == "cancelled"
            else:
                assert code == 2 and errors == b"invalid_request"
                assert tail[-1]["outcome"] == ("saved" if case == "duplicate" else "failed")
            if case != "duplicate":
                assert all(m["event"] != "committed" for m in tail)

    asyncio.run(check())
    assert not list(tmp_path.iterdir())
