"""Exercise the child as a process, through its two pipes. No conformance adapter or installed service."""

import asyncio
import filecmp
import json
import os
import re
import subprocess
import sys
from contextlib import asynccontextmanager, nullcontext
from pathlib import Path
from queue import Queue
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest
import pair_matrix
import sidecar_host as host
import sidecar_cli
from peerdrop_py.v2 import link, receive, frames
from sidecar_cli import retry_allowed
from test_app_contract import API, BINDINGS, EXAMPLES, validate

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
        HELLO + b'{"op":"receive","job":"j1","into":"private-example","advertise":false}\n',
        HELLO + b'{"op":"retry","job":"j1","delivery":"private-example","attempt":2,"accept_copy":true}\n',
        HELLO + b'{"op":"fetch","job":"j1","delivery":"d","link":"peerdrop://private-example","into":"."}\n',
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


@pytest.mark.parametrize("accept", [True, False])
def test_selected_file(env, tmp_path, accept):
    source, into = tmp_path / "chosen data.bin", tmp_path / "in"
    source.write_bytes(os.urandom(12345))
    invitation = tmp_path / "recipient.link"
    sender = env | {"PEERDROP_HOME": str(tmp_path / "sender")}

    async def run():
        listening = asyncio.get_running_loop().create_future()

        async def ready(frame):
            listening.set_result(frame)

        async def decide(offer):
            assert offer["items"] == [source.name] and offer["bytes"] == source.stat().st_size
            return offer["items"] if accept else None

        receiver = asyncio.create_task(
            host.run(env, "receive", into=str(into), advertise=True, observe=ready, decide=decide)
        )
        done, _ = await asyncio.wait([receiver, listening], return_when=asyncio.FIRST_COMPLETED)
        if receiver in done:
            pytest.fail((await receiver)[-1]["outcome"])
        endpoint = listening.result()
        peer, port = endpoint["peer"], endpoint["port"]
        probed = await host.run(sender, "probe", peer=peer, port=port)
        assert probed[-1]["outcome"] == "profile"
        invitation.write_text(link.write(link.Link(peer, "push", [], [f"127.0.0.1:{port}"], None)), "utf-8")
        sent = await host.run(sender, "send", delivery="chosen", link=str(invitation), source=str(source))
        got = await receiver
        expected = "saved" if accept else "declined"
        assert sent[-1]["outcome"] == got[-1]["outcome"] == expected
        assert sum(frame["event"] == "ended" for frame in got) == 1
        again = await host.run(sender, "retry", delivery="chosen", attempt=2)
        assert again[-1]["outcome"] == ("arrived" if accept else "declined")

    asyncio.run(run())
    if accept:
        assert (into / source.name).read_bytes() == source.read_bytes()
    else:
        assert not into.exists() or not list(into.iterdir())


def test_fetch(env, tmp_path, built_cli):
    source, into = tmp_path / "share.bin", tmp_path / "in"
    source.write_bytes(os.urandom(4097))
    invitation, home = tmp_path / "share.secret", tmp_path / "owner"

    async def run():
        async with pair_matrix.cli(built_cli, home, "serve", "--local", "--port", "0", "--once") as server:
            assert json.loads(await server.stdout.readline())["event"] == "ready"
            args = ("token", "create", "--share", source, "--uses", "1", "--link-file", invitation)
            async with pair_matrix.cli(built_cli, home, *args) as grant:
                await grant.communicate()
                assert grant.returncode == 0
            got = await host.run(env, "fetch", delivery="pull", link=str(invitation), into=str(into))
            assert got[-1]["outcome"] == "saved"
            assert (into / source.name).read_bytes() == source.read_bytes()
            assert (await host.run(env, "check", delivery="pull"))[-1]["outcome"] == "arrived"

    asyncio.run(run())


@pytest.mark.parametrize("op, outcome", [("receive", "arrived"), ("send", "saved"), ("fetch", "received")])
def test_host_rejects_a_premature_receipt(monkeypatch, op, outcome):
    first = {"event": "started", "job": "j1"}
    last = {"event": "ended", "job": "j1", "outcome": outcome}
    monkeypatch.setattr(host, "child", lambda env: nullcontext())
    monkeypatch.setattr(host, "begin", AsyncMock(return_value=first))
    monkeypatch.setattr(host, "event", AsyncMock(return_value=last))
    monkeypatch.setattr(host, "shutdown", AsyncMock())
    with pytest.raises(ValueError):
        asyncio.run(host.run({}, op))


def test_host_stops_reading_a_child_that_never_ends(monkeypatch):
    first = {"event": "started", "job": "j1"}
    endless = AsyncMock(return_value={"event": "peer", "job": "j1"})
    monkeypatch.setattr(host, "child", lambda env: nullcontext())
    monkeypatch.setattr(host, "begin", AsyncMock(return_value=first))
    monkeypatch.setattr(host, "event", endless)
    with pytest.raises(ValueError):
        asyncio.run(host.run({}, "discover"))
    assert endless.await_count == 63


def test_the_guide_names_every_ending():
    guide = (BINDINGS / "stdio.md").read_text("utf-8").split("## How a job ends")[1].split("\n## ")[0]
    outcomes, reasons = (set(re.findall(r"^\| `(\w+)` \|", part, re.M)) for part in guide.split("| `reason` |"))
    assert outcomes - {"outcome"} == {*API["outcomes"], "arrived", "discovered", "profile", "refused"}
    code = "".join(PROGRAM.with_name(name).read_text("utf-8") for name in ("sidecar.py", "sidecar_cli.py"))
    assert reasons == set(re.findall(r'reason(?:": |=)"(\w+)"', code))


@pytest.mark.parametrize("command,flag", [("cancel", "cancelled"), ("pause", "paused")])
def test_stop_before_retry_claims_the_record(monkeypatch, tmp_path, command, flag):
    monkeypatch.setenv("PEERDROP_HOME", str(tmp_path))
    stopped = asyncio.Event()
    requests = Queue()
    events = []

    async def execute(program, home, request, notify, decision, active):
        active.set()
        notify("running")
        try:
            await asyncio.wait_for(stopped.wait(), 2)
        except TimeoutError:
            return {"outcome": "saved"}
        return {"outcome": flag}

    async def stop(*args):
        assert args[-3:] == (command, "--", "delivery")
        if calls.await_count == 1:
            return {"ok": True, flag: False}
        stopped.set()
        return {"ok": True, flag: True}

    def emit(event, **fields):
        events.append((event, fields))
        if event == "running":
            requests.put({"op": command, "job": "j1"})
        if event == "ended":
            requests.put({"op": "shutdown"})

    monkeypatch.setattr(sidecar_cli, "execute", execute)
    calls = AsyncMock(side_effect=stop)
    monkeypatch.setattr(sidecar_cli, "call", calls)
    retry = {"job": "j1", "op": "retry", "delivery": "delivery", "attempt": 2}
    asyncio.run(sidecar_cli.operate(None, retry, requests.get, emit))
    assert calls.await_count == 2
    assert events[-1][1]["outcome"] == flag


def test_expired_receive_does_not_let_a_late_answer_change_the_result(monkeypatch, tmp_path):
    monkeypatch.setenv("PEERDROP_HOME", str(tmp_path))
    requests = Queue()
    terminal = []

    async def execute(program, home, request, notify, decision, active):
        notify("offered", prompt="p", items=["a"])
        async with asyncio.timeout(0):
            await decision

    def emit(event, **fields):
        if event == "ended":
            terminal.append(fields)
            requests.put({"op": "consent", "job": "j1", "prompt": "p", "accept": True})
            requests.put({"op": "shutdown"})

    monkeypatch.setattr(sidecar_cli, "execute", execute)
    receiver = {"op": "receive", "job": "j1", "into": str(tmp_path), "advertise": True}
    end = asyncio.run(sidecar_cli.operate(None, receiver, requests.get, emit))
    assert end == {"op": "shutdown"}
    assert terminal == [{"job": "j1", "outcome": "failed", "reason": "no_answer"}]


def test_only_a_persons_refusal_is_a_decline():
    for reason in ("busy", "storage_full", "no_answer", "too_large", "user_declined"):
        result = sidecar_cli.terminal({"ok": False, "exit": 3, "reason": reason})
        assert result["outcome"] == ("declined" if reason == "user_declined" else "failed")
        assert result["reason"] == reason


def test_retry_needs_two_matching_signals():
    record = {"outcome": "paused", "id": "d", "recovery": "retry"}
    check = {"id": "d", "state": "partial", "exit": 5, "recovery": "retry"}
    assert retry_allowed(record, check)
    for change in (
        {"id": "e"},
        {"state": "active"},
        {"skipped": 1},
        {"reason": "future"},
        {"recovery": "confirm_copy"},
    ):
        assert not retry_allowed(record, check | change)
    for outcome in ("user_declined", "cancelled", "future"):
        assert not retry_allowed(record | {"outcome": outcome}, check)


def test_bounded_discovery(monkeypatch):
    """Exercise the discovery adapter without polling other computers on the LAN."""

    async def call(program, home, *args):
        if args == ("describe",):
            return {
                "ok": True,
                "commands": [{"command": "peerdrop " + c} for c in sidecar_cli.COMMANDS],
                "recovery_actions": API["recovery"],
            }
        assert args == ("discover", "--time", "1s")
        return {"ok": True, "peers": [{"id": str(i), "protocol": 2, "claims": "ignored"} for i in range(80)]}

    monkeypatch.setattr(sidecar_cli, "call", call)
    seen = []

    def notify(event, **fields):
        assert event == "peer" and set(fields) == {"peer", "protocol"}
        seen.append(fields)

    result = asyncio.run(sidecar_cli.execute(None, None, {"op": "discover"}, notify, None, None))
    assert result == {"outcome": "discovered", "more": 48} and len(seen) == 32


@pytest.mark.parametrize(
    ("choice", "previous"),
    [("one", None), ("stale", None), ("disconnect", None), ("one", "sender"), ("one", "receiver")],
)
def test_inspected_selection(env, tmp_path, built_cli, choice, previous):
    sending = built_cli
    if previous:
        if not (binary := os.getenv("PEERDROP_PREVIOUS_CLI")):
            pytest.skip("set PEERDROP_PREVIOUS_CLI to the earlier executable")
        earlier = Path(binary).resolve(strict=True)
        assert not filecmp.cmp(earlier, built_cli, shallow=False), "supply two distinct builds"
        if previous == "sender":
            sending = earlier
        else:
            env["PEERDROP_CLI"] = str(earlier)
    into = tmp_path / "received"
    files = [tmp_path / name for name in ("keep", "skip")]
    for source in files:
        source.write_bytes(os.urandom(1024))

    async def run():
        async with host.child(env) as child:
            await host.begin(child, "receive", "j1", into=str(into), advertise=True)
            ready = await host.event(child)
            assert ready["event"] == "listening"
            invitation = tmp_path / "local.link"
            target = link.Link(ready["peer"], "push", [], [f"127.0.0.1:{ready['port']}"], None)
            invitation.write_text(link.write(target), "utf-8")
            args = ("send", *files, "--to", invitation, "--protocol", "2", "--local", "--attempts", "1")
            async with pair_matrix.cli(sending, tmp_path / "out", *args) as sender:
                offer = await host.event(child)
                assert offer["event"] == "offered" and set(offer["items"]) == {"keep", "skip"}
                if choice == "disconnect":
                    child.stdin.close()
                else:
                    prompt = "expired" if choice == "stale" else offer["prompt"]
                    await host.write(child, op="consent", job="j1", prompt=prompt, accept=True, selected=["keep"])
                if choice == "one":
                    assert (await host.event(child))["selected"] == ["keep"]
                    committed = await host.event(child)
                    assert committed.get("item") == "keep", committed
                    ended = await host.event(child)
                    assert ended["outcome"] == "partial" and ended["not_arrived"] == {"skip": "skipped"}
                    await host.shutdown(child)
                    reply = json.loads((await sender.communicate())[0])
                    assert reply["items"]["counts"] == {"saved": 1, "skipped": 1}
                    assert (into / "keep").read_bytes() == files[0].read_bytes()
                else:
                    assert (await host.event(child))["outcome"] == ("failed" if choice == "stale" else "cancelled")
                    assert await child.wait() == (2 if choice == "stale" else 0)
                    assert (await child.stderr.read()).strip() == (b"invalid_request" if choice == "stale" else b"")
                    assert not (into / "keep").exists()
                assert not (into / "skip").exists()

    asyncio.run(run())


@pytest.mark.parametrize("case", ["pause", "cancel", "late-cancel", "disconnect", "lost-receipt", "crash"])
def test_reconnect(env, tmp_path, case, monkeypatch):
    source, into = tmp_path / "payload.bin", tmp_path / "in"
    source.write_bytes(os.urandom(2 << 20))
    boundary, release = asyncio.Event(), asyncio.Event()
    original = receive.Serving._say_all
    prompts = 0

    async def consent(offer):
        nonlocal prompts
        prompts += 1
        assert [i["path"] for i in offer["items"]] == [source.name]
        if case == "cancel":
            boundary.set()
            await asyncio.Future()
        return True

    take_streams = receive.Serving._take_streams

    async def hold_data(session, *args):
        if case == "pause" and prompts == 1:
            boundary.set()
            await asyncio.Future()
        if case == "crash":
            boundary.set()
            await release.wait()
        await take_streams(session, *args)

    async def at_receipt(session, message, entries, offer):
        if case in ("late-cancel", "disconnect", "lost-receipt") and message["type"] == "complete":
            assert (into / source.name).read_bytes() == source.read_bytes()
            boundary.set()
            await release.wait()
            if case != "late-cancel":
                session.conn.close(frames.DONE, b"")
                return
        await original(session, message, entries, offer)

    async def exchange(invitation):
        async with host.child(env) as child:
            await host.begin(child, "send", "j3", delivery="trial", link=str(invitation), source=str(source))
            assert (await host.event(child))["event"] == "running"
            await asyncio.wait_for(boundary.wait(), 15)
            if case == "crash":
                child.kill()
                await child.wait()
                # The CLI it started still holds the delivery, so nothing may start a second one.
                held = (await host.run(env, "retry", delivery="trial", attempt=2))[-1]
                assert held["state"] == "running" and held["recovery"] == "check", held
            elif case == "disconnect":
                child.stdin.close()
                assert not await child.wait()
            elif case != "lost-receipt":
                action = "pause" if case == "pause" else "cancel"
                await host.stop(child, "j3", action)
                assert (await host.event(child))["event"] == action + "_requested"
            release.set()
            if case not in ("disconnect", "crash"):
                end = await host.event(child)
                assert end["event"] == "ended"
                expected = {
                    "pause": "paused",
                    "cancel": "cancelled",
                    "late-cancel": "saved",
                    "lost-receipt": "unconfirmed",
                }
                assert end["outcome"] == expected[case]
                if case == "lost-receipt":
                    assert end["recovery"] == "check"
                    child.kill()
                    await child.wait()
                else:
                    if case == "late-cancel":
                        await host.stop(child, "j3", "cancel")
                    await host.shutdown(child)
        checked = (await host.run(env, "check", delivery="trial"))[-1]
        async with asyncio.timeout(40):
            while case == "crash" and checked["outcome"] != "arrived":
                await asyncio.sleep(0.2)
                checked = (await host.run(env, "check", delivery="trial"))[-1]
        if case == "pause":
            assert checked.get("recovery") == "retry"
        elif case == "cancel":
            assert checked["outcome"] == "cancelled" and "recovery" not in checked
        else:
            assert checked["outcome"] in ("arrived", "saved")
        repeated = (await host.run(env, "retry", delivery="trial", attempt=2))[-1]
        if case == "cancel":
            assert repeated["outcome"] == "cancelled" and not list(into.glob("*.bin"))
        else:
            assert repeated["outcome"] in ("saved", "arrived")
            assert list(into.glob("*.bin")) == [into / source.name]
            assert (into / source.name).read_bytes() == source.read_bytes()
        assert prompts == (2 if case == "pause" else 1)

    async def run():
        peer = await pair_matrix.Receiver.open(tmp_path / "receiver", True)
        try:
            async with pair_matrix.listening(tmp_path, peer, into, consent) as invitation:
                await exchange(invitation)
        finally:
            release.set()
            await peer.endpoint.close()

    monkeypatch.setattr(receive.Serving, "_say_all", at_receipt)
    monkeypatch.setattr(receive.Serving, "_take_streams", hold_data)
    asyncio.run(run())


class FakeStdin:
    def __init__(self):
        self.frames = []

    def write(self, data):
        self.frames.append(json.loads(data))

    async def drain(self):
        return None


@pytest.mark.parametrize(
    "reply",
    [
        {"event": "error", "reason": "unsupported_version"},
        {
            "event": "ready",
            "v": 1,
            "app": "peerdrop-app/2",
            "operations": ["send_sample", "consent", "cancel", "shutdown", "send"],
            "max_frame": host.MAX_FRAME,
            "max_pending": 1,
        },
        {
            "event": "ready",
            "v": 2,
            "app": "peerdrop-app/1",
            "operations": ["send_sample", "consent", "cancel", "shutdown", "send"],
            "max_frame": host.MAX_FRAME,
            "max_pending": 1,
        },
    ],
)
def test_host_refuses_incompatible_major_before_sending_a_job(reply):
    async def check():
        stdin = FakeStdin()
        stdout = asyncio.StreamReader()
        stdout.feed_data(json.dumps(reply, separators=(",", ":")).encode() + b"\n")
        stdout.feed_eof()
        process = SimpleNamespace(stdin=stdin, stdout=stdout)
        with pytest.raises(ValueError):
            await host.begin(process, "send", "j1", delivery="d1")
        assert stdin.frames == [{"op": "hello", "v": 1}]

    asyncio.run(check())


def test_newer_host_on_older_child_refuses_unknown_op_before_sending_a_job():
    older_ready = {
        "event": "ready",
        "v": 1,
        "app": "peerdrop-app/1",
        "operations": ["send_sample", "consent", "cancel", "shutdown", "send", "check"],
        "max_frame": host.MAX_FRAME,
        "max_pending": 1,
    }

    async def check():
        for unsupported in ("fetch", "pause", "external"):
            stdin = FakeStdin()
            stdout = asyncio.StreamReader()
            stdout.feed_data(json.dumps(older_ready, separators=(",", ":")).encode() + b"\n")
            stdout.feed_eof()
            process = SimpleNamespace(stdin=stdin, stdout=stdout)
            with pytest.raises(ValueError):
                await host.begin(process, unsupported, "j1", delivery="d1")
            assert stdin.frames == [{"op": "hello", "v": 1}]

        stdin = FakeStdin()
        stdout = asyncio.StreamReader()
        stdout.feed_data(json.dumps(older_ready, separators=(",", ":")).encode() + b"\n")
        stdout.feed_data(b'{"event":"started","job":"j1","attempt":1,"delivery":"d1"}\n')
        stdout.feed_eof()
        process = SimpleNamespace(stdin=stdin, stdout=stdout)
        started = await host.begin(process, "send", "j1", delivery="d1")
        assert started["event"] == "started" and len(stdin.frames) == 2 and stdin.frames[1]["op"] == "send"

    asyncio.run(check())


@pytest.mark.parametrize(
    "described",
    [
        {
            "ok": True,
            "v": 2,
            "commands": [{"command": "peerdrop " + c} for c in sidecar_cli.COMMANDS],
            "recovery_actions": API["recovery"],
        },
        {
            "ok": True,
            "v": 1,
            "commands": [{"command": "peerdrop " + c} for c in sidecar_cli.COMMANDS if c != "fetch"],
            "recovery_actions": API["recovery"],
        },
    ],
)
def test_sidecar_cli_refuses_incompatible_program_before_offer(monkeypatch, described):
    seen = []

    @asynccontextmanager
    async def cli(program, home, *args):
        seen.append(args)
        stdout = asyncio.StreamReader()
        stdout.feed_data(json.dumps(described).encode() + b"\n")
        stdout.feed_eof()
        yield SimpleNamespace(stdout=stdout, wait=AsyncMock(return_value=0))

    monkeypatch.setattr(sidecar_cli, "cli", cli)
    request = {"op": "send", "delivery": "d1", "source": "/tmp/a", "link": "/tmp/b"}
    with pytest.raises(ValueError):
        asyncio.run(sidecar_cli.execute(None, None, request, lambda *_, **__: None, None, asyncio.Event()))
    assert seen == [("describe",)]


def test_unchanged_host_across_three_release_window(tmp_path, built_cli, monkeypatch):
    oldest_env = os.getenv("PEERDROP_OLDEST_CLI")
    previous_env = os.getenv("PEERDROP_PREVIOUS_CLI")
    if not oldest_env or not previous_env:
        pytest.skip("set PEERDROP_OLDEST_CLI and PEERDROP_PREVIOUS_CLI to test the three-release window")
    oldest = Path(oldest_env).resolve(strict=True)
    previous = Path(previous_env).resolve(strict=True)
    current = built_cli
    assert not filecmp.cmp(oldest, previous, shallow=False)
    assert not filecmp.cmp(previous, current, shallow=False)
    assert not filecmp.cmp(oldest, current, shallow=False)

    def env_for(program, home):
        return os.environ | {
            "PEERDROP_CLI": str(program),
            "PEERDROP_HOME": str(home),
            "TEMP": str(tmp_path),
            "TMP": str(tmp_path),
            "TMPDIR": str(tmp_path),
        }

    # Unchanged host sends and recovers a lost receipt across oldest -> previous -> current and back.
    source = tmp_path / "window.bin"
    source.write_bytes(bytes(range(256)) * 16)
    original = receive.Serving._say_all

    async def swap_lost_receipt(name, first_cli, second_cli):
        case_dir = tmp_path / name
        home, inbox = case_dir / "sender", case_dir / "in"
        home.mkdir(parents=True)
        prompts = 0
        dropped = False

        async def consent(offer):
            nonlocal prompts
            prompts += 1
            assert [i["path"] for i in offer["items"]] == [source.name]
            return True

        async def lose(session, message, entries, offer):
            nonlocal dropped
            if message["type"] == "complete":
                assert (inbox / source.name).read_bytes() == source.read_bytes()
                dropped = True
                session.conn.close(frames.DONE, b"")
                return
            await original(session, message, entries, offer)

        peer = await pair_matrix.Receiver.open(case_dir / "receiver", True)
        try:
            monkeypatch.setattr(receive.Serving, "_say_all", lose)
            async with pair_matrix.listening(case_dir, peer, inbox, consent) as invitation:
                sent = await host.run(
                    env_for(first_cli, home),
                    "send",
                    delivery="window",
                    link=str(invitation),
                    source=str(source),
                )
                assert dropped and sent[-1]["outcome"] == "unconfirmed" and sent[-1]["recovery"] == "check"
                checked = await host.run(env_for(second_cli, home), "check", delivery="window")
                assert checked[-1]["outcome"] in ("arrived", "saved")
                assert prompts == 1
                assert list(inbox.iterdir()) == [inbox / source.name]
                assert (inbox / source.name).read_bytes() == source.read_bytes()
        finally:
            monkeypatch.setattr(receive.Serving, "_say_all", original)
            await peer.endpoint.close()

    async def run_all():
        for name, first_cli, second_cli in (
            ("oldest-to-previous", oldest, previous),
            ("previous-to-current", previous, current),
            ("oldest-to-current", oldest, current),
            ("current-to-previous", current, previous),
            ("previous-to-oldest", previous, oldest),
            ("current-to-oldest", current, oldest),
        ):
            await swap_lost_receipt(name, first_cli, second_cli)

    asyncio.run(run_all())
