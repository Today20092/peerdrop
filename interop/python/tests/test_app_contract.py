"""Validate the host examples independently of the CLI's existing output schema."""

import asyncio
import json
import subprocess
from pathlib import Path

import pair_matrix
import pytest
from live import digests
from peerdrop_py.v2 import frames, receive

ROOT = Path(__file__).resolve().parents[3]
BINDINGS = ROOT / "docs/bindings"
API = json.loads((BINDINGS / "application-v1.json").read_text("utf-8"))
TRACES = json.loads((BINDINGS / "send-traces.json").read_text("utf-8"))
EXAMPLES = TRACES["examples"]


def validate(trace):
    """One interactive push, with one item selected. Check only the fields this draft specifies."""
    assert TRACES["contract"] == API["contract"]
    assert trace[0]["event"] == "started" and trace[-1]["event"] == "ended"
    prompt, offered, selected, committed = None, set(), set(), set()
    for index, body in enumerate(trace):
        event = body["event"]
        assert event in API["events"]
        assert all(body.get(k, value) == value for k, value in TRACES["scope"].items())
        assert set(API["events"][event]) <= (TRACES["scope"] | body).keys()
        if event in {"offered", "accepted_by_grant"}:
            assert prompt is None and not selected
            assert isinstance(body["items"], list) and body["items"]
            assert all(isinstance(i, str) and i for i in body["items"])
        match event:
            case "started":
                assert index == 0 and type(body["attempt"]) is int and body["attempt"] > 0
            case "offered":
                assert isinstance(body["prompt"], str) and body["prompt"]
                prompt, offered = body["prompt"], set(body["items"])
                assert len(offered) == len(body["items"])
            case "accepted":
                assert not selected and prompt and prompt == body["prompt"]
                assert isinstance(body["selected"], list) and len(body["selected"]) == 1
                selected = set(body["selected"])
                assert selected and selected <= offered
            case "accepted_by_grant":
                # Nobody was asked, and a grant takes the whole offer.
                assert "prompt" not in body and len(body["items"]) == 1
                selected = set(body["items"])
            case "progress" | "committed":
                assert body["item"] in selected - committed
                if event == "committed":
                    committed.add(body["item"])
                else:
                    assert type(body["bytes"]) is int and body["bytes"] >= 0
            case "ended":
                assert index == len(trace) - 1 and body["outcome"] in API["outcomes"]
                if committed:
                    assert committed == selected and body["outcome"] == "saved"
                if body["outcome"] == "saved":
                    assert committed
                if body["outcome"] == "received":
                    assert selected and not committed
                if body["outcome"] == "declined":
                    assert prompt and body.get("prompt") == prompt and not selected and not body.get("recovery")
                if action := body.get("recovery"):
                    assert action in API["recovery"]
                    assert body["outcome"] in {"failed", "partial", "unconfirmed"}
                    if body["outcome"] == "unconfirmed":
                        assert action in {"check", "confirm_copy"}


@pytest.mark.parametrize("trace", EXAMPLES.values(), ids=EXAMPLES.keys())
def test_host_examples(trace):
    validate(trace)
    assert API["recovery"]["confirm_copy"] == "human_only"
    assert API["defaults"]["allow_copy"] is False


def test_reject_impossible_or_unsafe_results():
    saved, refused = EXAMPLES["cancel-lost-to-commit"], EXAMPLES["refused"]
    grant = EXAMPLES["taken-by-grant"]
    for invalid in (
        grant[:2] + [saved[1]] + grant[2:],
        saved[:2] + grant[1:],
        [grant[0], dict(grant[1], items=[""]), dict(grant[2], item=""), grant[3]],
        saved + [saved[-1]],
        saved[:-1],
        saved[:-1] + [{"event": "ended", "outcome": "cancelled"}],
        saved[:2] + [dict(saved[2], prompt="expired")] + saved[3:],
        saved[:2] + [dict(saved[2], selected=["other"])] + saved[3:],
        saved[:2] + [dict(saved[2], selected=["a", "a"])] + saved[3:],
        saved[:3] + [dict(saved[3], bytes=-1)] + saved[4:],
        saved[:3] + [dict(saved[3], job="different")] + saved[4:],
        [saved[0], {"event": "ended", "outcome": "received"}],
        [saved[0], {"event": "ended", "outcome": "declined", "prompt": None}],
        refused[:-1] + [dict(refused[-1], recovery="retry")],
        [saved[0], {"event": "ended", "outcome": "unconfirmed", "recovery": "retry"}],
    ):
        with pytest.raises(AssertionError):
            validate(invalid)


def test_describe_and_describe_send(tmp_path, built_cli):
    def describe(*args):
        return json.loads(subprocess.check_output([built_cli, "describe", *args, "--home", tmp_path], timeout=10))

    full, send = describe(), describe("send")
    assert full["ok"] and send["ok"] and full["v"] == send["v"] == API["cli_v"]
    assert not {"reasons", "recovery_actions", "exit_codes", "streams"} & send.keys()
    commands = {c["command"]: c for c in full["commands"]}
    assert send["commands"] == [commands["peerdrop send"]]
    assert set(API["exit_codes"].values()) <= {e["code"] for e in full["exit_codes"]}
    errors = API["errors"]
    assert errors["policy"].keys() <= {e["reason"] for e in full["reasons"]}
    assert errors["unknown_reason"] == errors["unknown_recovery"] == "stop"
    assert errors["policy"]["user_declined"] == "stop"
    assert errors["policy"]["unconfirmed"] == "check_first"
    assert API["recovery"].keys() <= full["recovery_actions"].keys()
    assert "--accept-copy" in full["recovery_actions"]["confirm_copy"]
    for op in API["operations"].values():
        if op.get("status") == "proposed":
            assert "command" not in op
            continue
        command = "peerdrop " + op["command"]
        assert set(op.get("options", [])) <= {o["option"].split()[0] for o in commands[command]["options"]}
        if "events" in op:
            assert set(op["events"]) <= set(dict(full["streams"])[command])


@pytest.mark.parametrize(
    "case", ["refused", "lost-receipt", "host-disconnect", "cancel-pending", "cancel-after-commit"]
)
def test_live_host_reconciles_the_same_delivery(case, built_cli, tmp_path, monkeypatch):
    """Drive Rust from a Python host. Record no private ID, link, name or diagnostic."""
    home, inbox = tmp_path / "sender", tmp_path / "in"
    source = tmp_path / "out" / "sample.bin"
    source.parent.mkdir()
    source.write_bytes(bytes(range(256)) * 2)
    expected = digests(source.parent)
    boundary, release = asyncio.Event(), asyncio.Event()
    original = receive.Serving._say_all
    events: list[dict] = [{"event": "started", "attempt": 1}]
    prompt = "q3" if case == "refused" else "q4"

    async def consent(offer):
        assert not digests(inbox)
        assert [(i["path"], i["size"]) for i in offer["items"]] == [(source.name, source.stat().st_size)]
        events.append({"event": "offered", "prompt": prompt, "items": ["a"]})
        if case == "refused":
            return False
        if case == "cancel-pending":
            boundary.set()
            await asyncio.Future()  # a sender cancellation must release the unanswered question
        events.append({"event": "accepted", "prompt": prompt, "selected": ["a"]})
        return True

    async def final_page(session, message, entries, offer):
        if message["type"] == "complete":
            assert digests(inbox) == expected
            boundary.set()
            if case in {"host-disconnect", "cancel-after-commit"}:
                await release.wait()
            if case in {"lost-receipt", "host-disconnect"}:
                session.conn.close(frames.DONE, b"")
                return
        await original(session, message, entries, offer)

    async def request(*args):
        async with pair_matrix.cli(built_cli, home, *args) as process:
            output, _ = await process.communicate()
            return process.returncode, json.loads(output)

    async def send_once(invitation):
        options = ("--to", invitation, "--protocol", "2", "--local", "--id", "trial", "--attempts", "1")
        async with pair_matrix.cli(built_cli, home, "send", source, *options) as process:
            if case == "host-disconnect":
                await boundary.wait()
                process.kill()
                await process.wait()
                release.set()
                return None, None  # a dead process sent no terminal event
            if case.startswith("cancel-"):
                await boundary.wait()
                events.append({"event": "cancel_requested"})
                # Once the send ends, the host no longer needs the cancellation helper.
                async with pair_matrix.cli(built_cli, home, "cancel", "trial"):
                    release.set()
                    await process.wait()
            output, _ = await process.communicate()
            return process.returncode, json.loads(output)

    async def exchange(peer):
        async with pair_matrix.listening(tmp_path, peer, inbox, consent) as invitation:
            code, reply = await send_once(invitation)
            if case != "host-disconnect":
                assert reply is not None
            if case == "refused":
                assert code == API["exit_codes"]["declined"] and reply["reason"] == "user_declined"
                assert "recovery" not in reply and not digests(inbox)
                events.append({"event": "ended", "outcome": "declined", "reason": reply["reason"], "prompt": prompt})
            elif case == "cancel-pending":
                assert code == API["exit_codes"]["cancelled"] and reply["reason"] == "cancelled"
                assert not digests(inbox)
                events.append({"event": "ended", "outcome": "cancelled", "reason": reply["reason"]})
            elif case == "cancel-after-commit":
                assert code == 0 and reply["items"]["counts"] == {"saved": 1}
                assert digests(inbox) == expected
                events.extend([{"event": "committed", "item": "a"}, {"event": "ended", "outcome": "saved"}])
            else:
                if case == "lost-receipt":
                    assert code == API["exit_codes"]["unconfirmed"] and reply["reason"] == "unconfirmed"
                else:
                    assert reply is None and code is None
                # The host resolves uncertainty with a read-only check, including after a crash.
                events.append(
                    {"event": "ended", "outcome": "unconfirmed", "reason": "unconfirmed", "recovery": "check"}
                )
                _, listed = await request("list")
                observed = "unknown" if case == "host-disconnect" else "unconfirmed"
                assert [r["outcome"] for r in listed["transfers"]] == [observed]
                for action in ("check", "retry"):
                    code, result = await request(action, "trial")
                    assert code == 0 and result["state"] == "arrived"
                    assert digests(inbox) == expected
            validate(events)
            assert sum(e["event"] == "offered" for e in events) == 1
            if case in EXAMPLES:
                assert events == EXAMPLES[case]

    async def run():
        peer = await pair_matrix.Receiver.open(tmp_path / "receiver", True)
        try:
            async with asyncio.timeout(30):
                await exchange(peer)
                assert all(task.done() for task in peer.serving)
        finally:
            await peer.endpoint.close()

    monkeypatch.setattr(receive.Serving, "_say_all", final_page)
    asyncio.run(run())


def test_the_rust_receiver_can_decline_the_same_offer(built_cli, tmp_path):
    """The CLI answers its own question ID. The independent sender observes the reason."""
    source, inbox = tmp_path / "sample.bin", tmp_path / "in"
    source.write_bytes(bytes(range(256)) * 2)

    async def run():
        peer = await pair_matrix.Receiver.open(tmp_path / "python", False)
        try:
            async with asyncio.timeout(30):
                reason, _ = await pair_matrix.to_rust(built_cli, tmp_path, peer, source, inbox, accept=False)
                assert not digests(inbox)
                assert reason == EXAMPLES["refused"][-1]["reason"]
        finally:
            await peer.endpoint.close()

    asyncio.run(run())
