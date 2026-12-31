"""Real Rust ↔ Python invitations on loopback (§11.2–3). Each joiner gets its own home."""

import asyncio
import json
import mmap
import os
from contextlib import AsyncExitStack, asynccontextmanager
from dataclasses import replace
from pathlib import Path
from tempfile import TemporaryDirectory

import pytest
from pair_matrix import cli, listening, question
from peerdrop_kit.script import loopback
from peerdrop_py import rules
from peerdrop_py.peer import Peer
from peerdrop_py.v2 import capability, code, link
from peerdrop_py.v2.pair import pair
from peerdrop_py.v2.pull import fetch
from peerdrop_py.v2.send import push
from peerdrop_py.v2.session import Control
from test_peer import run
from test_v2_pair import Play

both = pytest.mark.parametrize("host", ["rust", "python"])
codes = pytest.mark.parametrize("kind", ["short", "pair"])


def require_loopback(program):
    # A release or an older debug build would ignore the test switch and advertise on the LAN.
    with program.open("rb") as file, mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as binary:
        if binary.find(b"PEERDROP_TEST_LOOPBACK") < 0:
            pytest.fail("build the current debug CLI and pair example for loopback-only tests")


@pytest.fixture
def homes(built_cli, loopback_only, monkeypatch):
    require_loopback(built_cli)
    monkeypatch.setenv("PEERDROP_TEST_LOOPBACK", "1")
    # Remove the generated invitations and temporary identities even on failure.
    with TemporaryDirectory() as folder:
        yield Path(folder)


@asynccontextmanager
async def device(home, listen=False):
    peer = await Peer.open(home, listen)
    try:
        yield peer
    finally:
        await peer.endpoint.close()


async def command(program, home, *args):
    async with cli(program, home, *args) as process:
        output, _ = await process.communicate()
        reply = json.loads(output)
        assert process.returncode == 0 and reply.get("ok") is True
        return reply


async def answer(program, home, event, yes):
    await command(program, home, "approve" if yes else "decline", "--", event["id"])


def local(shown):
    target = link.parse(shown["link"])
    assert target.addrs and target.addrs == loopback(target.addrs)
    assert not target.relays and not target.hosts
    return target


def test_discovery_is_off(built_cli, homes):
    async def go():
        # A live discovery stream would wait the full two minutes, past the test deadline.
        reply = await command(built_cli, homes / "observer", "discover", "--time", "120s")
        assert reply["peers"] == []

    run(go())


@asynccontextmanager
async def invitation(program, root, host, kind, mode="cli"):
    """The CLI replaces old invitations. Use the SDK example to keep one or set a zero lifetime."""
    home, inbox = root / "host", root / "in"
    if host == "python":
        async with device(home, True) as peer:
            peer.contacts_only = True
            if kind == "pair":
                peer.pairing = "code"
                extension = capability.X_PAKE_PAIR
            else:
                peer.short_code = True
                extension = capability.X_SHORT_CODE

            async def no(_):
                return False

            said = None if mode == "resume" else peer.codes.open(extension, 0 if mode == "expired" else 600)
            async with listening(root, peer, inbox, no) as path:
                yield link.parse(path.read_text("utf-8")), said, peer
        return

    if mode == "cli":
        args = ("pair", "open") if kind == "pair" else ("serve", "--inbox", inbox)
        async with cli(program, home, *args, "--local", "--experimental-code") as server:
            target = local(json.loads(await server.stdout.readline()))
            shown = json.loads(await server.stdout.readline())
            yield target, code.parse(shown["code"]), server
        return

    example = program.parent / "examples" / f"pair{program.suffix}"
    if not example.is_file() and not os.getenv("CI"):
        pytest.skip("needs the Rust pair example")
    require_loopback(example)
    args = [] if mode == "new" else [mode]
    server = await asyncio.create_subprocess_exec(
        example,
        home,
        "listen",
        "code" if kind == "pair" else "short",
        *args,
        stdout=asyncio.subprocess.PIPE,
        env=os.environ | {"PEERDROP_HOME": str(home)},
    )
    try:
        assert server.stdout
        shown = json.loads(await server.stdout.readline())
        yield local(shown), code.parse(shown["code"]) if shown["code"] else None, server
    finally:
        if server.returncode is None:
            server.kill()
        await server.wait()


async def attempt(program, home, host, kind, target, said, *, accept=False):
    """Decline pairing at the joiner unless both people are going to accept."""
    if host == "rust":
        async with device(home) as peer:
            if kind == "short":
                out = await push(peer, target, text="sample", code=said)
                if "tried too often" in out.get("error", ""):
                    return "stopped"
                return out.get("declined") or out.get("error") or out["items"][0]["status"]

            async def confirm(number, fingerprint):
                return {} if accept else None

            try:
                await pair(peer, target, confirm, said)
                return "paired"
            except rules.Declined as refused:
                return refused.reason
            except rules.Lost:
                return "connection_lost"
            except ValueError as e:
                if "tried too often" not in str(e):
                    raise
                return "stopped"

    home.mkdir(exist_ok=True)
    typed, to = home / "invitation", home / "target.link"
    typed.write_text(said.text, "utf-8")
    to.write_text(link.write(target), "utf-8")
    args = ("pair", "join") if kind == "pair" else ("send", "--text", "sample", "--attempts", "1")
    async with cli(program, home, *args, "--local", "--to", to, "--experimental-code", typed) as joining:
        async for line in joining.stdout:
            reply = json.loads(line)
            if reply.get("event") == "asked":
                await answer(program, home, reply, accept)
            else:
                await joining.wait()
                if reply.get("reason"):
                    return reply["reason"]
                assert joining.returncode == 0 and reply.get("ok")
                return "paired" if reply.get("paired") else "sent"
        pytest.fail("joiner gave no result")


def wrong(said):
    prefix, _, last = said.text.rpartition("-")
    return code.parse(prefix + ("-able" if last != "able" else "-about"))


def exchanges(monkeypatch, host, *, interrupt=None, barrier=None):
    """Count admissions, not connections. Stop before confirmation, leaving both peers' accounting intact."""
    admitted = []
    say = Control.say
    checkpoint = "x-pake-confirm" if host == "rust" else "x-pake-share"

    async def observe(control, message):
        if message["type"] == checkpoint:
            admitted.append(True)
            if len(admitted) == interrupt:
                raise rules.Lost
            if barrier and len(admitted) <= 2:
                await barrier.wait()
        await say(control, message)

    monkeypatch.setattr(Control, "say", observe)
    return admitted


@pytest.mark.parametrize("host,restart", [("rust", False), ("python", False), ("rust", True), ("python", True)])
@codes
def test_three_attempts(built_cli, homes, monkeypatch, host, kind, restart):
    async def go():
        admitted = exchanges(monkeypatch, host, interrupt=2)
        async with AsyncExitStack() as stack:
            first = invitation(built_cli, homes, host, kind, "new" if restart else "cli")
            target, said, _ = await stack.enter_async_context(first)

            async def join(name, typed):
                return await attempt(built_cli, homes / name, host, kind, target, typed)

            assert await join("first", wrong(said)) == "unauthorized"
            assert await join("cut", said) == "connection_lost"
            if restart:
                identity = target.peer
                await stack.aclose()
                reopened = invitation(built_cli, homes, host, kind, "resume")
                target, _, _ = await stack.enter_async_context(reopened)
                assert target.peer == identity
            assert await join("third", wrong(said)) == "unauthorized"
            assert len(admitted) == 3
            assert await join("fourth", said) == "unauthorized"
            assert len(admitted) == 3

    run(go())


@both
@codes
def test_one_use_even_after_no(built_cli, homes, monkeypatch, host, kind):
    async def go():
        admitted = exchanges(monkeypatch, host, barrier=asyncio.Barrier(2))
        async with invitation(built_cli, homes, host, kind) as (target, said, server):

            async def join(name):
                return await attempt(built_cli, homes / name, host, kind, target, said)

            async with asyncio.TaskGroup() as group:
                racers = [group.create_task(join(name)) for name in ("a", "b")]
                if host == "rust" and kind == "short":
                    await answer(built_cli, homes / "host", await question(server.stdout), False)
            assert sorted(task.result() for task in racers) == ["unauthorized", "user_declined"]
            assert len(admitted) == 2
            assert await join("again") == "unauthorized"
            assert len(admitted) == 2
            assert not list((homes / "in").rglob("*"))

    run(go())


@both
@codes
def test_expired(built_cli, homes, monkeypatch, host, kind):
    async def go():
        admitted = exchanges(monkeypatch, host)
        async with invitation(built_cli, homes, host, kind, "expired") as (target, said, _):
            assert await attempt(built_cli, homes / "a", host, kind, target, said) == "unauthorized"
            assert not admitted

    run(go())


@both
@codes
def test_used_after_restart(built_cli, homes, host, kind):
    async def go():
        async with invitation(built_cli, homes, host, kind, "new") as (first, said, _):
            result = await attempt(built_cli, homes / "a", host, kind, first, said)
            # Only the Rust example takes the file. A no also spends the invitation.
            assert result == ("saved" if host == "rust" and kind == "short" else "user_declined")
        async with invitation(built_cli, homes, host, kind, "resume") as (again, _, _):
            assert again.peer == first.peer
            assert await attempt(built_cli, homes / "b", host, kind, again, said) == "unauthorized"

    run(go())


@both
@codes
def test_joiner_budget(built_cli, homes, monkeypatch, host, kind):
    """Restart one joiner between tries. Even a different, willing host must never get a fourth share."""

    async def go():
        shares = []
        method = "say" if host == "rust" else "hear"
        original = getattr(Control, method)

        async def observe(control, *args):
            result = await original(control, *args)
            message = args[0] if method == "say" else result
            if message["type"] == "x-pake-share" and "slot" in message:
                shares.append(True)
            return result

        monkeypatch.setattr(Control, method, observe)
        other = homes / "other"
        other.mkdir()
        async with invitation(built_cli, homes, host, kind) as (right, said, _):
            async with invitation(built_cli, other, host, kind) as (different, _, _):
                for count in range(1, 4):
                    assert await attempt(built_cli, homes / "joiner", host, kind, different, said) == "unauthorized"
                    assert len(shares) == count
            result = await attempt(built_cli, homes / "joiner", host, kind, right, said)
            assert result in ("link_damaged", "stopped")
            assert len(shares) == 3

    run(go())


async def paired(program, home, peer):
    listed = await command(program, home, "pair", "list")
    assert [(p["peer"], p["paired"]) for p in listed["peers"]] == [(peer.id, True)]
    assert not (await command(program, home, "token", "list"))["tokens"]
    [contact] = peer.trust.peers()
    assert peer.trust.paired(contact["peer"])
    return contact["peer"]


def test_python_offers_after_restart(built_cli, homes):
    async def go():
        rust, python = homes / "host", homes / "guest"
        inbox, got = homes / "in", homes / "got"
        async with invitation(built_cli, homes, "rust", "pair") as (target, said, server):
            async with asyncio.TaskGroup() as group:
                joining = group.create_task(attempt(built_cli, python, "rust", "pair", target, said, accept=True))
                await answer(built_cli, rust, await question(server.stdout), True)
                assert await server.wait() == 0
            assert joining.result() == "paired"

        async with device(python) as peer:
            rust_id = await paired(built_cli, rust, peer)
            async with cli(built_cli, rust, "serve", "--local", "--inbox", inbox) as serving:
                target = local(json.loads(await serving.stdout.readline()))
                assert target.peer == rust_id
                result = await fetch(peer, replace(target, mode="pull"), got)
                assert result.get("declined") == "unauthorized"
                async with asyncio.TaskGroup() as group:
                    sending = group.create_task(push(peer, target, text="sample"))
                    asked = await question(serving.stdout)
                    assert asked["paired"] and not list(inbox.rglob("*"))
                    await answer(built_cli, rust, asked, False)
                assert sending.result().get("declined") == "user_declined"
            assert (await command(built_cli, rust, "unpair", peer.id))["unpaired"]
            async with cli(built_cli, rust, "serve", "--local", "--inbox", inbox) as serving:
                target = local(json.loads(await serving.stdout.readline()))
                assert (await push(peer, target, text="again")).get("declined") == "unauthorized"
        assert not any(p.is_file() for folder in (inbox, got) for p in folder.rglob("*"))

    run(go())


def test_rust_offers_after_restart(built_cli, homes):
    async def go():
        rust = homes / "rust"
        play = Play(homes)
        await play.add("host", "desk")
        host = play.devices["host"]

        async def yes(request):
            host.requests.append(request)
            return {}

        async def send():
            # A link starts a new identity. Address the remembered peer by id.
            args = ("send", "--text", "sample", "--to", play.ids["host"], "--local", "--attempts", "1")
            async with cli(built_cli, rust, *args) as sending:
                output, _ = await sending.communicate()
                return json.loads(output).get("reason")

        try:
            host.peer.pairing, host.peer.confirm = "code", yes
            said = host.peer.codes.open(capability.X_PAKE_PAIR, 600)
            assert await attempt(built_cli, rust, "python", "pair", host.link, said, accept=True) == "paired"
            await play.restart("host", {})
            rust_id = await paired(built_cli, rust, host.peer)
            assert [r["peer"] for r in host.requests] == [rust_id]
            host.to_offers = "no"
            assert await send() == "user_declined"
            assert len(host.asked) == 1
            assert host.peer.trust.unpair(rust_id)
            await play.restart("host", {})
            host.peer.contacts_only = False
            assert await send() == "unauthorized"
            assert len(host.asked) == 1 and not host.files() and not host.partial()
        finally:
            await host.stop()

    run(go())
