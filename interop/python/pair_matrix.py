"""Focused v2 loopback transfers and offline per-cell comparisons. Pair evidence is independent of role conformance."""

import argparse
import asyncio
import json
import os
import platform
import re
import secrets
import ssl
import subprocess
import tempfile
import threading
import tomllib
from contextlib import asynccontextmanager, contextmanager, nullcontext, suppress
from dataclasses import replace
from datetime import UTC, date, datetime, timedelta
from ipaddress import ip_address
from pathlib import Path
from urllib.parse import urlsplit

import kit
import live
from blake3 import blake3
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import NameOID
from live import digests
from live_v2 import ends, without_a_token
from peerdrop_kit.browser import WebPeer
from peerdrop_kit.script import loopback
from peerdrop_py import rules
from peerdrop_py.bindings import lan_quic, lan_tcp
from peerdrop_py.peer import Peer, Store
from peerdrop_py.v2 import capability, frames, link
from peerdrop_py.v2.pause import Stop, Stops
from peerdrop_py.v2.persistent import connect
from playwright.async_api import async_playwright

HERE = Path(__file__).resolve().parent
ARCHIVE = HERE.parent / "clean-room" / "app"
MINIMAL = {
    "clean-room-to-rust": ("minimal-sender", "agent-cli"),
    "rust-to-clean-room": ("agent-cli", "minimal-receiver"),
}
# A page is only reached by a relay, and a test has a local one. Only `private_only` lets the command name
# it, and the page counts it as public (v2 §5.2), so both ways are refused. These cells pin that.
BROWSER = {
    "rust-to-browser": ("agent-cli", "browser-durable"),
    "browser-to-rust": ("browser-durable", "agent-cli"),
}
# The other peers have their own reports, so that the six-job reports keep their meaning.
SCOPES = {"clean-room": MINIMAL, "browser": BROWSER}
EVIDENCE = {"clean-room": ("bytes_match", "saved_receipt"), "browser": ("inbox_empty", "refused_route")}
PYTHON_DIRECTIONS = {
    "python-a-to-b": ("full-peer", "full-peer"),
    "python-b-to-a": ("full-peer", "full-peer"),
}
PYTHON_LAN = {direction: (direction, "file") for direction in PYTHON_DIRECTIONS}
PYTHON_LAN.update({f"{direction}-refuse": (direction, "refuse") for direction in PYTHON_DIRECTIONS})
PYTHON_LAN["python-a-to-b-cancel"] = ("python-a-to-b", "cancel")
PYTHON_LAN["python-a-to-b-folder"] = ("python-a-to-b", "folder")
LAN_SCOPES = {"lan-tcp": PYTHON_LAN, "lan-quic": PYTHON_LAN}
NOT_RUN = {
    "clean-room": {
        "python-both-ways": "untested",
        "folder-and-refusal": "untested",
        "relay": "unsupported",
        "token-and-fetch": "unsupported",
        "failed-role-checks": "known-failures",
    },
    "browser": {
        "python-both-ways": "untested",
        "browser-to-browser": "untested",
        "firefox-and-webkit": "untested",
        "page-without-storage": "untested",
        "public-relay": "needs-the-internet",
        "folder-from-page": "unsupported",
        "pipe-from-page": "unsupported",
        "direct-route": "unsupported",
        "android-ios": "hardware-unavailable",
    },
    "lan-tcp": {
        "rust-both-ways": "tested-in-cargo-test-lan",
        "physical-lan": "untested-in-loopback-matrix",
        "vpn-listener-windows": "open-in-335",
        "security-review": "pending-before-default",
    },
    "lan-quic": {
        "rust-both-ways": "tested-in-cargo-test-lan",
        "physical-lan": "untested-in-loopback-matrix",
        "aioquic-client-cert-switch": "test-only-in-aioquic",
        "slow-reader-backpressure": "unbounded-receive-buffer",
        "security-review": "pending-before-default",
    },
}
DIRECTIONS = {
    "python-to-rust": ("full-peer", "agent-cli"),
    "rust-to-python": ("agent-cli", "full-peer"),
}
JOBS = {direction: (direction, "file") for direction in DIRECTIONS}
JOBS.update({f"{direction}-refuse": (direction, "refuse") for direction in DIRECTIONS})
JOBS["rust-to-python-cancel"] = ("rust-to-python", "cancel")
JOBS["rust-to-python-folder"] = ("rust-to-python", "folder")
COVERAGE = {
    "browser-durable": "untested",
    "browser-handed_off": "untested",
    "previous-to-current": "untested",
    "independent-minimal": "unsupported-by-runner",
    "android-ios": "hardware-unavailable",
    "upstream-apps": "untested",
    "network-change": "manual-required",
    "interrupted-write": "untested",
    "restart": "untested",
    "lost-receipt": "untested",
}
CONTEXT = {
    "version": 2,
    "profile": "peerdrop-profiles/1",
    "kit": kit.VERSION,
    "network": "loopback",
    "binding": "iroh",
    "storage": "durable",
    "protocol": "/peerdrop/2",
}
COMMAND = "uv run --frozen --project interop/python python interop/python/pair_matrix.py --peer target/debug/peerdrop"


class Receiver(Peer):
    """Record only negotiated registry names. An application can observe the session here."""

    negotiated = None

    async def connected(self, session, first):
        self.negotiated = session.negotiated
        await super().connected(session, first)


@asynccontextmanager
async def cli(program, home, *args):
    process = await asyncio.create_subprocess_exec(
        program, "--home", home, *args, env=os.environ | {"PEERDROP_HOME": str(home)},
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    )  # fmt: skip
    try:
        yield process
    finally:
        if process.returncode is None:
            with suppress(ProcessLookupError):
                process.kill()
        await process.wait()


@asynccontextmanager
async def listening(folder, peer, inbox, consent):
    """Expose only the local test peer and stop all of this exchange's tasks on exit."""
    peer.inbox, peer.ask = inbox, consent
    invitation = folder / "target.link"
    invitation.write_text(link.write(without_a_token(peer)), "utf-8")
    serving = asyncio.create_task(peer.serve())
    try:
        yield invitation
    finally:
        tasks = [serving, *peer.serving]
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)


async def to_python(program, folder, peer, source, inbox, *, decide=None):
    questions = 0
    valid = False
    paths = [source, *source.rglob("*")] if source.is_dir() else [source]
    manifest = {
        p.relative_to(source.parent).as_posix(): ("dir", None) if p.is_dir() else ("file", p.stat().st_size)
        for p in paths
        if not p.is_dir() or not any(p.iterdir())
    }

    async def consent(offer):
        nonlocal questions, valid
        questions += 1
        items = offer["items"]
        actual = {i["path"]: (i["kind"], i.get("size") if i["kind"] == "file" else None) for i in items}
        valid = questions == 1 and len(items) == len(manifest) and actual == manifest
        return valid and (decide is None or await decide())

    async with listening(folder, peer, inbox, consent) as invitation:
        args = ("send", source, "--to", invitation, "--local", "--protocol", "2", "--attempts", "1")
        async with cli(program, folder / "rust", *args) as run:
            output, _ = await run.communicate()
            reply = json.loads(output)
            if run.returncode == 3 and reply.get("reason") == "user_declined" and valid:
                return "user_declined", peer.negotiated
            saved = reply.get("items", {}).get("counts") == {"saved": len(manifest)}
            confirmed = run.returncode == 0 and reply.get("ok") is True and saved and valid
            return "saved" if confirmed else None, peer.negotiated


async def question(events):
    while line := await events.readline():
        event = json.loads(line)
        if event.get("event") == "asked":
            return event
    return None


async def to_rust(program, folder, peer, source, inbox, *, accept=True):
    async with cli(program, folder / "rust", "serve", "--local", "--inbox", inbox) as server:
        ready = json.loads(await server.stdout.readline())
        if ready.get("event") != "ready":
            return None, None
        target = link.parse(ready["link"])
        local = replace(target, addrs=loopback(target.addrs), relays=[], hosts=[])
        session = await connect(peer, local, takes=False)
        sending = asyncio.create_task(session.push(paths=[source]))
        asking = asyncio.create_task(question(server.stdout))
        try:
            done, _ = await asyncio.wait([asking, sending], return_when=asyncio.FIRST_COMPLETED)
            if sending in done:
                sending.result()  # propagate a local error without waiting for an impossible prompt
                return None, session.negotiated
            event = asking.result()
            if not event or (event.get("peer"), event.get("names"), event.get("bytes")) != (
                peer.id,
                [source.name],
                source.stat().st_size,
            ):
                return None, session.negotiated
            action = "approve" if accept else "decline"
            async with cli(program, folder / "rust", action, "--", event["id"]) as decision:
                output, _ = await decision.communicate()
                if decision.returncode or json.loads(output).get("ok") is not True:
                    return None, session.negotiated
            result = await sending
            if result.get("declined"):
                return result["declined"], session.negotiated
            saved = ends(result) == {source.name: "saved"}
            return "saved" if saved else None, session.negotiated
        except asyncio.CancelledError:
            session.conn.close(frames.DONE, b"")
            raise
        finally:
            asking.cancel()
            sending.cancel()
            await asyncio.gather(asking, sending, return_exceptions=True)
            await session.end()


async def cancel_pending(program, folder, peer, source, inbox):
    offered = asyncio.Event()

    async def consent(offer):
        if [(i["path"], i["size"]) for i in offer["items"]] == [(source.name, source.stat().st_size)]:
            offered.set()
        await asyncio.Future()

    home = folder / "rust"
    async with listening(folder, peer, inbox, consent) as invitation:
        args = ("send", source, "--to", invitation, "--local", "--protocol", "2", "--id", "trial", "--attempts", "1")
        async with cli(program, home, *args) as run:
            await offered.wait()
            async with cli(program, home, "cancel", "trial"):
                output, _ = await run.communicate()
            cancelled = run.returncode == 7 and json.loads(output).get("reason") == "cancelled"
            return "cancelled" if cancelled else None, peer.negotiated


async def minimal_exchange(program, folder, source, inbox, job, accept=True):
    receiving = job == "rust-to-clean-room"
    invitation = folder / "target.link"
    home = folder / "rust"
    inbox.mkdir()
    args = ("receive", inbox, "--max-bytes", "4096") if receiving else ("send", f"@{invitation}", source)
    rust = (
        ("send", source, "--to", invitation, "--local", "--protocol", "2", "--attempts", "1")
        if receiving
        else ("serve", "--local", "--inbox", inbox)
    )

    def start():
        # Start the installed command directly so stopping it also stops the listener on POSIX.
        command = ARCHIVE / ".venv" / ("Scripts/peerdrop-lite.exe" if os.name == "nt" else "bin/peerdrop-lite")
        return live.Run(
            folder / "logs",
            command,
            "--home",
            folder / "lite",
            *args,
            stdin=subprocess.PIPE,
            env=os.environ | {"PYTHONUTF8": "1"},
            cwd=ARCHIVE,
        )

    def invite(text):
        target = link.parse(text)
        local = replace(target, addrs=loopback(target.addrs), relays=[], hosts=[])
        if not local.addrs or local.token:
            raise ValueError("expected a direct tokenless invitation")
        invitation.write_text(link.write(local), "utf-8")

    lite = None
    try:
        if receiving:
            lite = start()
            while not (match := re.search(r"^(peerdrop://v2/\S+)\n", lite.text(), re.MULTILINE)):
                if lite.process.poll() is not None:
                    return False
                await asyncio.sleep(0.05)
            invite(match[1])
        async with cli(program, home, *rust) as peer:
            if lite is not None:
                while "Take them?" not in (offer := lite.text()):
                    if peer.returncode is not None or lite.process.poll() is not None:
                        return False
                    await asyncio.sleep(0.05)
                if f"\n    {source.name} (4.1 KB)\n" not in offer or "offers 1 items" not in offer:
                    return False
                lite.process.stdin.write(b"y\n" if accept else b"n\n")
                lite.process.stdin.flush()
                output, _ = await peer.communicate()
                reply = json.loads(output)
                return (
                    peer.returncode == 0
                    and reply.get("ok") is True
                    and reply.get("items", {}).get("counts") == {"saved": 1}
                )
            ready = json.loads(await peer.stdout.readline())
            invite(ready["link"])
            lite = start()
            event = await question(peer.stdout)
            if not event or event.get("names") != [source.name] or event.get("bytes") != source.stat().st_size:
                return False
            async with cli(program, home, "approve" if accept else "decline", "--", event["id"]) as decision:
                output, _ = await decision.communicate()
                if decision.returncode or json.loads(output).get("ok") is not True:
                    return False
            while lite.process.poll() is None:
                await asyncio.sleep(0.05)
            return lite.process.returncode == 0 and lite.text().split() == ["saved", source.name]
    finally:
        if lite is not None:
            lite.stop()
            lite.process.stdin.close()
            live.running.remove(lite)


async def browser_exchange(program, folder, source, inbox, job, web):
    """One file offered between the command and the page. True if the route was refused, by either side."""
    site, (relay, secure, ca) = web
    home = folder / "rust"
    route = ("--route-policy", "private_only", "--relay", secure, "--ca", ca)

    def to(peer, relays):
        return link.write(rules.Link(peer, "push", relays, [], ""))

    inbox.mkdir()
    async with async_playwright() as playwright:
        page = WebPeer(playwright.chromium, site, folder / "page")
        try:
            if not await page.open(relay=relay, **({"receive": "no"} if job == "browser-to-rust" else {})):
                raise RuntimeError("the page did not start")
            if job == "rust-to-browser":
                invitation = folder / "target.link"
                invitation.write_text(to(page.id, [secure]), "utf-8")
                args = ("send", source, "--to", invitation, *route, "--protocol", "2", "--attempts", "1")
                async with cli(program, home, *args) as sender:
                    output, _ = await sender.communicate()
                    asked = any(e["event"] == "asked" for e in page.events)
                    return not asked and json.loads(output).get("reason") == "route_policy"
            async with cli(program, home, "serve", *route, "--inbox", inbox) as server:
                ready = json.loads(await server.stdout.readline())
                await page.send(to(link.parse(ready["link"]).peer, []), [source], "trial")
                said = await page.until(lambda e: e["event"] == "ended", 30)
                got = [i["end"] for i in said["items"]]
                why = said.get("error") or ""
                return got == ["not_delivered"] and why.startswith("no route that both devices allow")
        finally:
            await page.close()


async def lan_python_exchange(binding, folder, source, inbox, job):
    """Two full Python peers exchanging files over `lan-tcp` or `lan-quic`, with iroh forbidden."""
    from iroh import iroh_ffi as iroh

    direction, case = PYTHON_LAN[job]
    mod = lan_tcp if binding == "lan-tcp" else lan_quic
    paths = [source, *source.rglob("*")] if source.is_dir() else [source]
    manifest = {
        p.relative_to(source.parent).as_posix(): ("dir", None) if p.is_dir() else ("file", p.stat().st_size)
        for p in paths
        if not p.is_dir() or not any(p.iterdir())
    }
    expected = digests(source.parent)

    def forbidden(*_, **__):
        raise RuntimeError("iroh endpoint forbidden in non-Rust LAN baseline")

    orig_bind = iroh.Endpoint.bind
    setattr(iroh.Endpoint, "bind", forbidden)
    peer_a = peer_b = None
    serving = None
    session = None
    try:
        store_a, store_b = Store(folder / "a"), Store(folder / "b")
        ep_a = await mod.Endpoint.bind(store_a.secret_key(), "127.0.0.1", 0)
        ep_b = await mod.Endpoint.bind(store_b.secret_key(), "127.0.0.1", 0)
        peer_a, peer_b = Receiver(ep_a, store_a), Receiver(ep_b, store_b)
        sender, receiver = (peer_a, peer_b) if direction == "python-a-to-b" else (peer_b, peer_a)
        questions = 0
        valid = False
        offered = asyncio.Event()

        async def consent(offer):
            nonlocal questions, valid
            questions += 1
            items = offer["items"]
            actual = {i["path"]: (i["kind"], i.get("size") if i["kind"] == "file" else None) for i in items}
            valid = questions == 1 and len(items) == len(manifest) and actual == manifest
            if case == "cancel":
                offered.set()
                await asyncio.Future()
            return valid and case != "refuse"

        receiver.inbox, receiver.ask = inbox, consent
        serving = asyncio.create_task(receiver.serve())
        target = rules.Link(receiver.id, "push", [], receiver.endpoint.bound_sockets(), None)
        session = await connect(sender, target, takes=False)
        if case == "cancel":
            wishes = Stops()
            sending = asyncio.create_task(session.push(paths=[source], wishes=wishes))
            await offered.wait()
            wishes.add(Stop("cancel"))
            result = await sending
            receipt = "cancelled" if result.get("cancelled") and valid else None
        else:
            result = await session.push(paths=[source])
            if case == "refuse":
                receipt = result.get("declined") if valid else None
            else:
                saved = all(item.get("status") == "saved" for item in result.get("items", []))
                receipt = "saved" if saved and len(result.get("items", [])) == len(manifest) and valid else None
        negotiated = session.negotiated
        features = sorted(name for name in capability.REGISTRY if negotiated and negotiated.has(name))
        if case in ("refuse", "cancel"):
            return {
                "inbox_empty": not digests(inbox),
                "outcome": receipt if receipt in ("cancelled", "user_declined", "saved") else None,
                "negotiated": features,
            }
        return {
            "bytes_match": digests(inbox) == expected,
            "saved_receipt": receipt == "saved",
            "negotiated": features,
        }
    finally:
        if session is not None:
            with suppress(Exception):
                await session.end()
        if serving is not None:
            tasks = [serving, *(peer_b.serving if direction == "python-a-to-b" else peer_a.serving)]
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
        for p in (peer_a, peer_b):
            if p is not None:
                with suppress(Exception):
                    await p.endpoint.close()
        setattr(iroh.Endpoint, "bind", orig_bind)


async def exchange(program, job, *, web=None, accept=True, binding=None):
    direction, case = (PYTHON_LAN if binding in LAN_SCOPES else JOBS).get(job, (job, "file"))
    # A child that was just killed can still hold its log on Windows.
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp:
        folder = Path(temp)
        source, inbox = folder / "out" / (secrets.token_hex(12) + ".bin"), folder / "in"
        source.parent.mkdir()
        if case == "folder":
            (source / "empty").mkdir(parents=True)
            (source / "a").write_bytes(bytes(range(256)))
            (source / "b").write_bytes(b"")
        else:
            source.write_bytes(bytes(range(256)) * 16)
        expected = digests(source.parent)
        if binding in LAN_SCOPES:
            return await lan_python_exchange(binding, folder, source, inbox, job)
        if job in MINIMAL:
            saved = await minimal_exchange(program, folder, source, inbox, job, accept)
            return {"bytes_match": digests(inbox) == expected, "saved_receipt": saved}
        if job in BROWSER:
            refused = await browser_exchange(program, folder, source, inbox, job, web)
            return {"inbox_empty": not digests(inbox), "refused_route": refused}
        receiving = direction == "rust-to-python"
        peer = await Receiver.open(folder / "python", receiving)
        try:

            async def refuse():
                return False

            args = program, folder, peer, source, inbox
            if case == "cancel":
                receipt, negotiated = await cancel_pending(*args)
            elif case == "refuse":
                if receiving:
                    receipt, negotiated = await to_python(*args, decide=refuse)
                else:
                    receipt, negotiated = await to_rust(*args, accept=False)
            else:
                send = to_python if receiving else to_rust
                receipt, negotiated = await send(*args)
            features = sorted(name for name in capability.REGISTRY if negotiated and negotiated.has(name))
            if case in ("refuse", "cancel"):
                return {
                    "inbox_empty": not digests(inbox),
                    "outcome": receipt if receipt in ("cancelled", "user_declined", "saved") else None,
                    "negotiated": features,
                }
            return {
                "bytes_match": digests(inbox) == expected,
                "saved_receipt": receipt == "saved",
                "negotiated": features,
            }
        finally:
            await peer.endpoint.close()


def delivered(cell, case="file"):
    features = cell.get("negotiated")
    positive = {"bytes_match", "saved_receipt"}
    negative = {"inbox_empty", "outcome"}
    observed = not negative.intersection(cell) and cell.get("bytes_match") is True and cell.get("saved_receipt") is True
    if case in ("refuse", "cancel"):
        outcome = "cancelled" if case == "cancel" else "user_declined"
        observed = (
            not positive.intersection(cell) and cell.get("inbox_empty") is True and cell.get("outcome") == outcome
        )
    return (
        observed
        and isinstance(features, list)
        and "multi_transfer" in features
        and all(isinstance(f, str) and f in capability.REGISTRY for f in features)
        and len(set(features)) == len(features)
    )


def valid_build(build, version):
    fields = {"revision", "blake3", "version"} if version == 2 else {"revision", "blake3"}
    if not isinstance(build, dict) or build.keys() != fields:
        return False
    if version == 2:
        label = build.get("version")
        if label is not None and not (isinstance(label, str) and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", label)):
            return False
    revision, digest = build["revision"], build.get("blake3")
    if revision is not None and not (isinstance(revision, str) and re.fullmatch("[a-f0-9]{40}", revision)):
        return False
    return isinstance(digest, str) and bool(re.fullmatch("[a-f0-9]{64}", digest))


def context(scope):
    if scope == "browser":
        return CONTEXT | {"scope": scope, "network": "loopback-relay", "storage": "per-cell"}
    if scope == "clean-room":
        return CONTEXT | {"scope": scope, "network": "loopback-invitation"}
    if scope in LAN_SCOPES:
        return CONTEXT | {"scope": scope, "binding": scope, "network": "loopback-no-iroh"}
    return CONTEXT


def context_valid(report, scope=None):
    if not isinstance(report, dict) or type(report.get("version")) is not int:
        return False
    version = report["version"]
    expected = context(scope)
    fields = expected.keys() | {"os", "builds", "contract_blake3", "verdict", "cells"}
    if version == 2:
        fields |= {"tested", "outside_focus"}
    if report.keys() - fields:
        return False
    label = report.get("kit")
    if not isinstance(label, str) or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", label):
        return False
    if version not in (1, 2) or (scope and version != 2):
        return False
    if not (expected | {"version": version, "kit": label}).items() <= report.items():
        return False
    if version == 2:
        try:
            if date.fromisoformat(report["tested"]).isoformat() != report["tested"]:
                return False
        except (TypeError, KeyError, ValueError):
            return False
        outside = report.get("outside_focus")
        coverage = NOT_RUN[scope] if scope else COVERAGE
        if not isinstance(outside, dict) or not outside or not outside.items() <= coverage.items():
            return False
    digest = report.get("contract_blake3")
    if not isinstance(digest, str) or not re.fullmatch("[a-f0-9]{64}", digest):
        return False
    builds = report.get("builds")
    if report.get("os") not in ("Windows", "Linux", "Darwin", "FreeBSD") or not isinstance(builds, dict):
        return False
    if scope in LAN_SCOPES:
        return builds.keys() == {"python"} and valid_build(builds["python"], version)
    if scope == "browser":
        web = builds.get("web")
        return (
            builds.keys() == {"web", "rust"}
            and valid_build(builds["rust"], version)
            and isinstance(web, dict)
            and web.keys() == {"blake3"}
            and isinstance(web["blake3"], str)
            and bool(re.fullmatch("[a-f0-9]{64}", web["blake3"]))
        )
    return builds.keys() == {scope or "python", "rust"} and all(valid_build(b, version) for b in builds.values())


def identity(job, version, scope=None):
    if scope in LAN_SCOPES:
        direction, case = PYTHON_LAN[job]
        sender, receiver = PYTHON_DIRECTIONS[direction]
        rerun = (
            f"uv run --frozen --project interop/python python interop/python/pair_matrix.py "
            f"--lan-binding {scope} --only {job}"
        )
        return dict(id=job, direction=direction, case=case, sender=sender, receiver=receiver, rerun=rerun)
    if scope:
        sender, receiver = SCOPES[scope][job]
        rerun = f"{COMMAND} --{scope}{' WEB --web-tool TOOL' if scope == 'browser' else ''} --only {job}"
        return dict(id=job, direction=job, case="file", sender=sender, receiver=receiver, rerun=rerun)
    direction, case = JOBS[job]
    sender, receiver = DIRECTIONS[direction]
    fields = {"direction": direction, "sender": sender, "receiver": receiver, "rerun": f"{COMMAND} --only {job}"}
    if version == 2:
        fields.update(id=job, case=case)
    return fields


def outcome(scope):
    return "unsupported" if scope == "browser" else "pass"


def observations(report, scope=None):
    """Only return known job IDs and checked observations, never raw adapter output."""
    if not context_valid(report, scope):
        return {}
    version = report["version"]
    cells = report.get("cells")
    if not isinstance(cells, list) or not all(isinstance(c, dict) for c in cells):
        return {}
    jobs = DIRECTIONS if version == 1 else LAN_SCOPES[scope] if scope in LAN_SCOPES else SCOPES.get(scope, JOBS)
    key = "direction" if version == 1 else "id"
    if any(not isinstance(c.get(key), str) or c[key] not in jobs for c in cells):
        return {}
    result = {}
    for cell in cells:
        job = cell[key]
        status = cell.get("status")
        fields = identity(job, version, scope)
        if job in result or not fields.items() <= cell.items():
            status = "invalid"
        elif scope in SCOPES and status == outcome(scope):
            if cell.keys() != fields.keys() | {"status", *EVIDENCE[scope]} or not all(
                cell[k] is True for k in EVIDENCE[scope]
            ):
                status = "invalid"
        elif status == "pass":
            allowed = fields.keys() | {
                "status",
                "negotiated",
                "bytes_match",
                "saved_receipt",
                "outcome",
                "inbox_empty",
            }
            case = PYTHON_LAN[job][1] if scope in LAN_SCOPES else JOBS[job][1]
            if (scope in SCOPES) or cell.keys() - allowed or not delivered(cell, case):
                status = "invalid"
        elif status not in ("skipped", "fail", "timeout", "error"):
            status = "invalid"
        result[job] = {
            "status": status,
            "negotiated": sorted(cell["negotiated"]) if (not scope or scope in LAN_SCOPES) and status == "pass" else [],
        }
    return result


def complete(report, expected):
    observed = observations(report)
    return (
        bool(observed)
        and report["contract_blake3"] == expected
        and observed.keys() == (DIRECTIONS if report["version"] == 1 else JOBS).keys()
        and all(o["status"] == "pass" for o in observed.values())
    )


def current_scope(report, scope=None):
    return report["kit"] == kit.VERSION and (
        report["version"] == 1 or report["outside_focus"] == NOT_RUN.get(scope, COVERAGE)
    )


def passed(report, expected):
    """A legacy pass covers only its two file transfers."""
    return complete(report, expected) and report.get("verdict") == "pass" and current_scope(report)


RELAY_CELLS = [
    f"{route}/{mode}/{direction}"
    for route in ("private_only", "auto_volunteer")
    for mode in ("durable", "downloads")
    for direction in ("cli-to-page", "page-to-cli")
]
RELAY_RERUN = "bash interop/studies/volunteer_browser.sh target/debug/peerdrop target/web"


def relay_outcome(route, mode, direction):
    if route == "private_only":
        return "route_policy"
    return "received" if direction == "cli-to-page" and mode == "downloads" else "saved"


def relay_like(report):
    return isinstance(report, dict) and ("schema" in report or "page_blake3" in report)


def relay_header(report):
    if not isinstance(report, dict):
        return False
    fields = {
        "schema",
        "kit",
        "contract_blake3",
        "platform",
        "route",
        "protocol",
        "playwright",
        "study_blake3",
        "cli_version",
        "cli_blake3",
        "page_blake3",
        "relay_bytes",
        "cells",
    }
    if report.keys() != fields:
        return False
    if report.get("schema") != 1 or report.get("protocol") != 2:
        return False
    if report.get("route") != "isolated HTTPS volunteer relay":
        return False
    if report.get("platform") not in ("Windows", "Linux", "Darwin", "FreeBSD"):
        return False
    label = report.get("kit")
    if not isinstance(label, str) or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", label):
        return False
    for key in ("contract_blake3", "cli_blake3", "page_blake3"):
        if not isinstance(report.get(key), str) or not re.fullmatch("[a-f0-9]{64}", report[key]):
            return False
    if not isinstance(report.get("playwright"), str) or not report["playwright"]:
        return False
    if report.get("cli_version") is not None and not isinstance(report["cli_version"], str):
        return False
    studies = report.get("study_blake3")
    if not isinstance(studies, dict) or not studies:
        return False
    if not all(
        isinstance(name, str) and name and isinstance(digest, str) and re.fullmatch("[a-f0-9]{64}", digest)
        for name, digest in studies.items()
    ):
        return False
    if type(report.get("relay_bytes")) is not int or report["relay_bytes"] < 0:
        return False
    return isinstance(report.get("cells"), list)


def relay_state(cell):
    keys = {"direction", "chromium", "page_receive_mode", "route", "outcome", "matched_bytes"}
    if not isinstance(cell, dict) or cell.keys() != keys:
        return "invalid", 0
    if not isinstance(cell["chromium"], str) or not cell["chromium"]:
        return "invalid", 0
    outcome = cell["outcome"]
    size = cell["matched_bytes"]
    if outcome not in ("route_policy", "saved", "received") or type(size) is not int or size < 0:
        return "invalid", 0
    return outcome, size


def relay_observations(report):
    if not relay_header(report):
        return None
    seen = {}
    for cell in report["cells"]:
        if not isinstance(cell, dict):
            return None
        route, mode, direction = (
            cell.get("route"),
            cell.get("page_receive_mode"),
            cell.get("direction"),
        )
        job = f"{route}/{mode}/{direction}"
        if job in seen or job not in RELAY_CELLS:
            return None
        state, size = relay_state(cell)
        claim = state == relay_outcome(route, mode, direction) and (size == 0 if route == "private_only" else size > 0)
        seen[job] = {"state": state, "bytes": size, "claim": claim}
    return seen


def compare_browser_relay(base, candidate, explanations=None):
    current = kit.contract()
    before, after = relay_observations(base), relay_observations(candidate)
    comparable = bool(
        before is not None
        and after is not None
        and base["kit"] == candidate["kit"] == kit.VERSION
        and base["contract_blake3"] == candidate["contract_blake3"] == current
        and base["platform"] == candidate["platform"]
        and base["playwright"] == candidate["playwright"]
    )
    rows = []
    for job in RELAY_CELLS:
        old, new = (before or {}).get(job), (after or {}).get(job)
        old_status = old["state"] if old else "untested"
        new_status = new["state"] if new else "untested"
        old_bytes = old["bytes"] if old else 0
        new_bytes = new["bytes"] if new else 0
        lost = bool(old and old["claim"] and (not (new and new["claim"]) or new_bytes < old_bytes))
        note = explanations.get(job) if isinstance(explanations, dict) else None
        rows.append(
            {
                "id": job,
                "base": old_status,
                "candidate": new_status,
                "base_bytes": old_bytes,
                "candidate_bytes": new_bytes,
                "lost_bytes": max(0, old_bytes - new_bytes) if lost else 0,
                "lost_claim": lost,
                "needs_explanation": lost and not (isinstance(note, str) and note.strip()),
                "rerun": RELAY_RERUN,
            }
        )

    claims = [item["claim"] for observed in (before, after) for item in (observed or {}).values()]
    ok = comparable and len(claims) == 2 * len(RELAY_CELLS) and all(claims)
    return {
        "comparison_version": 1,
        "comparable": comparable,
        "base_blake3": fingerprint(base),
        "candidate_blake3": fingerprint(candidate),
        "cells": rows,
        "verdict": "pass" if ok and not any(row["lost_claim"] for row in rows) else "alert",
    }


def compare(base, candidate, explanations=None):
    if relay_like(base) or relay_like(candidate):
        return compare_browser_relay(base, candidate, explanations)
    current = kit.contract()
    scope = base.get("scope") if isinstance(base, dict) else None
    if not isinstance(scope, str) or (scope not in SCOPES and scope not in LAN_SCOPES):
        scope = None
    jobs = LAN_SCOPES[scope] if scope in LAN_SCOPES else SCOPES.get(scope, JOBS)
    want = outcome(scope)
    before, after = observations(base, scope), observations(candidate, scope)
    comparable = bool(
        before
        and after
        and current_scope(base, scope)
        and current_scope(candidate, scope)
        and base["os"] == candidate["os"]
        and base["contract_blake3"] == candidate["contract_blake3"] == current
    )
    rows = []
    missing = {"status": "missing", "negotiated": []}
    for job in jobs:
        old, new = before.get(job, missing), after.get(job, missing)
        lost = sorted(set(old["negotiated"]) - set(new["negotiated"]))
        loss = old["status"] == want and (new["status"] != want or bool(lost))
        note = explanations.get(job) if isinstance(explanations, dict) else None
        rows.append(
            {
                "id": job,
                "base": old["status"],
                "candidate": new["status"],
                "lost_features": lost,
                "lost_claim": loss,
                "needs_explanation": loss and not (isinstance(note, str) and note.strip()),
                "rerun": identity(job, 2, scope)["rerun"],
            }
        )

    def verified(report, observed):
        if not scope:
            return passed(report, current)
        return (
            report.get("verdict") == want
            and observed.keys() == jobs.keys()
            and all(item["status"] == want for item in observed.values())
        )

    ok = comparable and verified(base, before) and verified(candidate, after) and candidate["version"] == 2
    return {
        "comparison_version": 1,
        "comparable": comparable,
        "base_blake3": fingerprint(base),
        "candidate_blake3": fingerprint(candidate),
        "cells": rows,
        "verdict": want if ok and not any(row["lost_claim"] for row in rows) else "alert",
    }


def fingerprint(report):
    return blake3(json.dumps(report, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def rust_version(program):
    with tempfile.TemporaryDirectory() as home, suppress(OSError, subprocess.TimeoutExpired):
        process = subprocess.run(
            [program, "--version"],
            env=os.environ | {"PEERDROP_HOME": home},
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=5,
        )
        match = re.fullmatch(rb"peerdrop ([0-9]+\.[0-9]+\.[0-9]+)", process.stdout.strip())
        if not process.returncode and match:
            return match[1].decode("ascii")
    return None


def executable_digest(program):
    binary = blake3()
    with program.open("rb") as stream:
        while part := stream.read(1024 * 1024):
            binary.update(part)
    return binary.hexdigest()


def web_digest(site):
    source = blake3()
    for path in sorted(p for p in Path(site).rglob("*") if p.is_file()):
        source.update(path.relative_to(site).as_posix().encode())
        source.update(blake3(path.read_bytes()).digest())
    return source.hexdigest()


def build_ids(program, revision, scope=None):
    minimal = scope == "clean-room"
    root = ARCHIVE if minimal else HERE
    version = tomllib.loads((root / "pyproject.toml").read_text("utf-8"))["project"]["version"]
    source = blake3()
    package = root / ("peerdrop_lite" if minimal else "peerdrop_py")
    for path in sorted([*package.rglob("*.py"), *package.rglob("*.txt"), root / "pyproject.toml", root / "uv.lock"]):
        source.update(path.relative_to(root).as_posix().encode())
        source.update(blake3(path.read_bytes()).digest())
    commit = ""
    with suppress(FileNotFoundError):
        inputs = [package.name, "pyproject.toml", "uv.lock"]
        status = subprocess.run(["git", "status", "--porcelain", "--", *inputs], cwd=root, capture_output=True)
        if not status.returncode and not status.stdout:
            head = subprocess.run(["git", "rev-parse", "HEAD"], cwd=root, capture_output=True, text=True)
            if not head.returncode:
                commit = head.stdout.strip()
    py_build = {
        "version": version,
        "revision": commit if re.fullmatch("[a-f0-9]{40}", commit) else None,
        "blake3": source.hexdigest(),
    }
    if scope in LAN_SCOPES:
        return {"python": py_build}
    digest = executable_digest(program)
    return {
        ("clean-room" if minimal else "python"): py_build,
        "rust": {"version": rust_version(program), "revision": revision, "blake3": digest},
    }


async def run(program, revision=None, only=None, *, scope=None, web=None, accept=True):
    """`web`: the folder of the page and what `web_relay` gave. `accept`: False for the control."""
    digest = kit.contract()
    report = {
        **context(scope),
        "contract_blake3": digest,
        "builds": build_ids(program, revision, scope),
        "os": platform.system(),
        "tested": datetime.now(UTC).date().isoformat(),
        "outside_focus": NOT_RUN.get(scope, COVERAGE).copy(),
        "cells": [],
    }
    if scope == "browser":
        assert web
        del report["builds"]["python"]
        report["builds"]["web"] = {"blake3": web_digest(web[0])}
    jobs = LAN_SCOPES[scope] if scope in LAN_SCOPES else SCOPES.get(scope, JOBS)
    for job in jobs:
        cell = identity(job, 2, scope)
        cell["status"] = "skipped"
        report["cells"].append(cell)
        if only and only != job:
            continue
        try:
            async with asyncio.timeout(90 if scope == "browser" else 45):
                if scope in LAN_SCOPES:
                    cell.update(await exchange(None, job, binding=scope))
                else:
                    cell.update(await exchange(program, job, **({"web": web, "accept": accept} if scope else {})))
            if scope in SCOPES:
                good = all(cell.get(k) is True for k in EVIDENCE[scope])
            else:
                good = delivered(cell, cell["case"])
            cell["status"] = outcome(scope) if good else "fail"
        except TimeoutError:
            cell["status"] = "timeout"
        except Exception:
            # Exception text, stderr and peer replies can contain private paths and invitations.
            cell["status"] = "error"
        if program is not None and executable_digest(program) != report["builds"]["rust"]["blake3"]:
            raise OSError("peer executable changed during the run")
    want = outcome(scope)
    if scope in LAN_SCOPES:
        good = all(c["status"] == want for c in report["cells"])
    elif scope:
        good = all(c["status"] == want for c in report["cells"])
    else:
        good = complete(report, digest)
    report["verdict"] = "partial" if only else want if good else "fail"
    return report


def prepare_clean_room():
    """Installs the archived client from its lockfile, in its own folder. Its code stays as it is."""
    return (
        subprocess.run(
            ["uv", "sync", "--frozen", "--inexact"],
            cwd=ARCHIVE,
            capture_output=True,
            env=os.environ | {"UV_PROJECT_ENVIRONMENT": str(ARCHIVE / ".venv")},
        ).returncode
        == 0
    )


def certificate(folder):
    """A self-signed one for 127.0.0.1, for the command's `--ca` and for the front of the relay."""
    key = ec.generate_private_key(ec.SECP256R1())
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "test relay")])
    made = (
        x509.CertificateBuilder()
        .subject_name(name)
        .issuer_name(name)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(datetime.now(UTC) - timedelta(days=1))
        .not_valid_after(datetime.now(UTC) + timedelta(days=1))
        .add_extension(x509.SubjectAlternativeName([x509.IPAddress(ip_address("127.0.0.1"))]), critical=False)
        .sign(key, hashes.SHA256())
    )
    pem, secret = folder / "ca.pem", folder / "key.pem"
    pem.write_bytes(made.public_bytes(serialization.Encoding.PEM))
    encoding, fmt = serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8
    secret.write_bytes(key.private_bytes(encoding, fmt, serialization.NoEncryption()))
    return pem, secret


@contextmanager
def tls_front(port, pem, key):
    """`https` on loopback before the relay on `port`: the command takes no relay without TLS."""

    async def pipe(source, sink):
        with suppress(OSError):
            while part := await source.read(65536):
                sink.write(part)
                await sink.drain()
        sink.close()

    async def serve(source, sink):
        there, back = await asyncio.open_connection("127.0.0.1", port)
        await asyncio.gather(pipe(source, back), pipe(there, sink), return_exceptions=True)

    context = ssl.create_default_context(ssl.Purpose.CLIENT_AUTH)
    context.load_cert_chain(pem, key)
    loop = asyncio.new_event_loop()  # its own: the caller may already run one
    thread = threading.Thread(target=loop.run_forever, daemon=True)
    thread.start()

    def there(work):
        return asyncio.run_coroutine_threadsafe(work, loop).result(10)

    async def stop():
        server.close()
        tasks = asyncio.all_tasks() - {asyncio.current_task()}
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)

    server = there(asyncio.start_server(serve, "127.0.0.1", 0, ssl=context))
    try:
        yield f"https://127.0.0.1:{server.sockets[0].getsockname()[1]}/"
    finally:
        there(stop())
        loop.call_soon_threadsafe(loop.stop)
        thread.join()
        loop.close()


@contextmanager
def web_relay(tool):
    """The relay of the web page's tool, loopback only, which ends with its stdin. Gives its URL for
    the page, the `https` one for the command, and the certificate that the command has to trust."""
    with (
        tempfile.TemporaryDirectory() as temp,
        subprocess.Popen([tool, "relay"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as running,
    ):
        assert running.stdin and running.stdout  # both are pipes
        try:
            url = running.stdout.readline().strip()
            pem, key = certificate(Path(temp))
            with tls_front(urlsplit(url).port, pem, key) as secure:
                yield url, secure, pem
        finally:
            running.stdin.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--peer", type=Path)
    mode.add_argument("--compare", type=Path, nargs=2, metavar=("BASE", "CANDIDATE"))
    mode.add_argument(
        "--lan-binding",
        choices=LAN_SCOPES,
        help="run a clean non-Rust Python pair over lan-tcp or lan-quic without iroh",
    )
    parser.add_argument("--explanations", type=Path, help="private JSON object of lost job IDs to reasons")
    parser.add_argument("--rust-revision", help="source commit of that binary, if known")
    other = parser.add_mutually_exclusive_group()
    other.add_argument("--clean-room", action="store_true", help="run the archived minimal peer separately")
    other.add_argument("--browser", type=Path, metavar="WEB", help="check the web page in this folder separately")
    parser.add_argument("--web-tool", type=Path, help="the built example `web`, for its test relay")
    parser.add_argument(
        "--control", action="store_true", help="with --clean-room, every receiver says no, so every cell must fail"
    )
    parser.add_argument(
        "--only", choices=JOBS | MINIMAL | BROWSER | PYTHON_LAN, help="reproduce a cell, leaving the matrix partial"
    )
    args = parser.parse_args()
    if args.compare:
        if (
            args.only
            or args.rust_revision
            or args.clean_room
            or args.browser
            or args.control
            or args.web_tool
            or args.lan_binding
        ):
            parser.error("choose a live run or an offline comparison")
        try:
            notes = json.loads(args.explanations.read_text("utf-8-sig")) if args.explanations else {}
            base, candidate = (json.loads(path.read_text("utf-8-sig")) for path in args.compare)
        except (ValueError, OSError):
            parser.error("cannot read comparison inputs")
        result = compare(base, candidate, notes)
        print(json.dumps(result, indent=2))
        return int(result["verdict"] == "alert")
    if args.explanations:
        parser.error("--explanations requires --compare")
    if args.lan_binding:
        if args.rust_revision or args.clean_room or args.browser or args.control or args.web_tool:
            parser.error("--lan-binding runs the non-Rust Python pair alone")
        if args.only and args.only not in PYTHON_LAN:
            parser.error("choose a job from the selected matrix")
        report = asyncio.run(run(None, None, args.only, scope=args.lan_binding))
        print(json.dumps(report, indent=2))
        return int(report["verdict"] != "pass")
    scope = "clean-room" if args.clean_room else "browser" if args.browser else None
    if args.only and args.only not in (SCOPES[scope] if scope else JOBS):
        parser.error("choose a job from the selected matrix")
    if args.control and scope != "clean-room":
        parser.error("--control goes with --clean-room; the six jobs have their refusal cases")
    if bool(args.browser) != bool(args.web_tool):
        parser.error("--browser and --web-tool go together")
    if args.rust_revision is not None and not re.fullmatch("[a-f0-9]{40}", args.rust_revision):
        parser.error("expected a full lower-case commit hash")
    if not args.peer.is_file():
        parser.error("the peer executable is missing")
    if args.clean_room and not prepare_clean_room():
        parser.error("cannot prepare the archived peer with uv sync --frozen")
    try:
        with web_relay(args.web_tool.resolve()) if args.browser else nullcontext() as relay:
            web = (args.browser.resolve(), relay) if args.browser else None
            options = {"scope": scope, "web": web, "accept": not args.control}
            report = asyncio.run(run(args.peer.resolve(), args.rust_revision, args.only, **options))
    except OSError:
        parser.error("the peer executable changed or could not be read. Rerun with a stable build.")
    print(json.dumps(report, indent=2))
    return int(report["verdict"] != ("unsupported" if scope == "browser" else "pass"))


if __name__ == "__main__":
    raise SystemExit(main())
