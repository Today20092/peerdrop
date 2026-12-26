"""One generated file each way on v2. Pair evidence is independent of role conformance."""

import argparse
import asyncio
import json
import os
import platform
import re
import secrets
import subprocess
import tempfile
from contextlib import asynccontextmanager, suppress
from dataclasses import replace
from pathlib import Path

import kit
from blake3 import blake3
from live import digests
from live_v2 import ends, without_a_token
from peerdrop_kit.script import loopback
from peerdrop_py.peer import Peer
from peerdrop_py.v2 import capability, frames, link
from peerdrop_py.v2.persistent import connect

HERE = Path(__file__).resolve().parent
DIRECTIONS = {
    "python-to-rust": ("full-peer", "agent-cli"),
    "rust-to-python": ("agent-cli", "full-peer"),
}
CONTEXT = {
    "version": 1,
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

    async def consent(offer):
        nonlocal questions
        questions += 1
        expected = questions == 1 and [(i.get("path"), i.get("size")) for i in offer["items"]] == [
            (source.name, source.stat().st_size)
        ]
        return expected and (decide is None or await decide())

    async with listening(folder, peer, inbox, consent) as invitation:
        args = ("send", source, "--to", invitation, "--local", "--protocol", "2", "--attempts", "1")
        async with cli(program, folder / "rust", *args) as run:
            output, _ = await run.communicate()
            reply = json.loads(output)
            if run.returncode == 3 and reply.get("reason") == "user_declined" and questions == 1:
                return "user_declined", peer.negotiated
            saved = reply.get("items", {}).get("counts") == {"saved": 1}
            confirmed = run.returncode == 0 and reply.get("ok") is True and saved and questions == 1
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


async def exchange(program, direction):
    with tempfile.TemporaryDirectory() as temp:
        folder = Path(temp)
        source, inbox = folder / "out" / (secrets.token_hex(12) + ".bin"), folder / "in"
        source.parent.mkdir()
        source.write_bytes(bytes(range(256)) * 16)
        expected = digests(source.parent)
        receiving = direction == "rust-to-python"
        peer = await Receiver.open(folder / "python", receiving)
        try:
            send = to_python if receiving else to_rust
            receipt, negotiated = await send(program, folder, peer, source, inbox)
            features = sorted(name for name in capability.REGISTRY if negotiated and negotiated.has(name))
            return {
                "bytes_match": digests(inbox) == expected,
                "saved_receipt": receipt == "saved",
                "negotiated": features,
            }
        finally:
            await peer.endpoint.close()


def delivered(cell):
    features = cell.get("negotiated")
    return (
        cell.get("bytes_match") is True
        and cell.get("saved_receipt") is True
        and isinstance(features, list)
        and "multi_transfer" in features
        and all(isinstance(f, str) and f in capability.REGISTRY for f in features)
        and len(set(features)) == len(features)
    )


def valid_build(build):
    if not isinstance(build, dict) or "revision" not in build:
        return False
    revision, digest = build["revision"], build.get("blake3")
    if revision is not None and not (isinstance(revision, str) and re.fullmatch("[a-f0-9]{40}", revision)):
        return False
    return isinstance(digest, str) and bool(re.fullmatch("[a-f0-9]{64}", digest))


def complete(report, expected):
    if not isinstance(report, dict) or type(report.get("version")) is not int:
        return False
    if not CONTEXT.items() <= report.items() or not isinstance(report.get("os"), str) or not report["os"].strip():
        return False
    if (
        not isinstance(expected, str)
        or not re.fullmatch("[a-f0-9]{64}", expected)
        or report.get("contract_blake3") != expected
    ):
        return False
    builds = report.get("builds")
    if not isinstance(builds, dict) or not all(valid_build(builds.get(name)) for name in ("python", "rust")):
        return False
    cells = report.get("cells")
    if not isinstance(cells, list) or len(cells) != len(DIRECTIONS) or not all(isinstance(c, dict) for c in cells):
        return False
    for direction, roles in DIRECTIONS.items():
        cell = next((c for c in cells if c.get("direction") == direction), None)
        if not cell or (cell.get("sender"), cell.get("receiver")) != roles:
            return False
        if cell.get("rerun") != f"{COMMAND} --only {direction}" or cell.get("status") != "pass" or not delivered(cell):
            return False
    return True


def passed(report, expected):
    """Recheck the evidence, including both directions, even for a report claiming success."""
    return complete(report, expected) and report.get("verdict") == "pass"


def build_ids(program, revision):
    binary = blake3()
    with program.open("rb") as stream:
        while part := stream.read(1024 * 1024):
            binary.update(part)
    source = blake3()
    for path in sorted((HERE / "peerdrop_py").rglob("*.py")):
        source.update(path.relative_to(HERE).as_posix().encode())
        source.update(blake3(path.read_bytes()).digest())
    commit = ""
    with suppress(FileNotFoundError):
        head = subprocess.run(["git", "rev-parse", "HEAD"], cwd=HERE, capture_output=True, text=True)
        if not head.returncode:
            commit = head.stdout.strip()
    return {
        "python": {"revision": commit if re.fullmatch("[a-f0-9]{40}", commit) else None, "blake3": source.hexdigest()},
        "rust": {"revision": revision, "blake3": binary.hexdigest()},
    }


async def run(program, revision=None, only=None):
    digest = kit.contract()
    report = {
        **CONTEXT,
        "contract_blake3": digest,
        "builds": build_ids(program, revision),
        "os": platform.system(),
        "cells": [],
    }
    for direction, (sender, receiver) in DIRECTIONS.items():
        cell = {
            "direction": direction,
            "sender": sender,
            "receiver": receiver,
            "rerun": f"{COMMAND} --only {direction}",
            "status": "skipped",
        }
        report["cells"].append(cell)
        if only and only != direction:
            continue
        try:
            async with asyncio.timeout(45):
                cell.update(await exchange(program, direction))
            cell["status"] = "pass" if delivered(cell) else "fail"
        except TimeoutError:
            cell["status"] = "timeout"
        except Exception:
            # Exception text, stderr and peer replies can contain private paths and invitations.
            cell["status"] = "error"
    report["verdict"] = "partial" if only else "pass" if complete(report, digest) else "fail"
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--peer", type=Path, required=True)
    parser.add_argument("--rust-revision", help="source commit of that binary, if known")
    parser.add_argument("--only", choices=DIRECTIONS, help="reproduce a cell, leaving the matrix partial")
    args = parser.parse_args()
    if args.rust_revision and not re.fullmatch("[a-f0-9]{40}", args.rust_revision):
        parser.error("expected a full lower-case commit hash")
    if not args.peer.is_file():
        parser.error("the peer executable is missing")
    report = asyncio.run(run(args.peer.resolve(), args.rust_revision, args.only))
    print(json.dumps(report, indent=2))
    return int(report["verdict"] != "pass")


if __name__ == "__main__":
    raise SystemExit(main())
