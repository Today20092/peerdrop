"""Interrupted v2 transfers between the Rust command and the Python peer, measured from outside."""

import argparse
import asyncio
import json
import os
import platform
import re
import secrets
import subprocess
import sys
import tempfile
from contextlib import asynccontextmanager, suppress
from dataclasses import replace
from datetime import UTC, datetime
from pathlib import Path

import kit
import pair_matrix as matrix
from live import digests
from peerdrop_kit.script import loopback
from peerdrop_py.v2 import link

HERE = Path(__file__).resolve().parent
PEER = HERE / "interruption_peer.py"
SIZE = 1 << 20
AFTER = 128 * 1024
RATE = 1 << 20
TIMEOUT = 30
FAULTS = ("cut", "sender-leaves", "kill-sender", "kill-receiver", "lost-receipt")
DIRECTIONS = ("rust-to-python", "python-to-rust")
BUILDS = ("current", "previous")
COMMAND = (
    "uv run --frozen --project interop/python python interop/python/interruption_matrix.py --peer target/debug/peerdrop"
)
EVIDENCE = ("initial_saved", "initial_file", "final_saved", "one_file", "bytes_match")


def cell_id(direction, fault, build):
    return f"{direction}-{fault}-{build}"


def cells(previous):
    builds = BUILDS if previous else ("current",)
    return [
        {"id": cell_id(direction, fault, build), "direction": direction, "fault": fault, "build": build}
        for build in builds
        for direction in DIRECTIONS
        for fault in FAULTS
        # The Python sender leaves by itself in "cut" already.
        if (direction, fault) != ("python-to-rust", "sender-leaves")
    ]


def identity(direction):
    sender, receiver = matrix.DIRECTIONS[direction]
    return {"sender": sender, "receiver": receiver}


def passed(cell, fault):
    return (
        cell.get("initial_saved") is False
        and cell.get("initial_file") is (fault == "lost-receipt")
        and cell.get("final_saved") is True
        and cell.get("one_file") is True
        and cell.get("bytes_match") is True
    )


def partial_bytes(inbox):
    folder = inbox / ".peerdrop-partial"
    if not folder.is_dir():
        return 0
    return sum(file.stat().st_size for file in folder.rglob("*") if file.is_file() and file.suffix != ".tree")


@asynccontextmanager
async def rust_cli(program, home, *args):
    env = os.environ | {"PEERDROP_HOME": str(home), "PEERDROP_TEST_SILENCE": "3"}
    process = await asyncio.create_subprocess_exec(
        program,
        "--home",
        home,
        *args,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        limit=1 << 20,
    )
    try:
        yield process
    finally:
        if process.returncode is None:
            with suppress(ProcessLookupError):
                process.kill()
        await process.wait()


async def wait_partial(inbox, process):
    while partial_bytes(inbox) < AFTER:
        if process.returncode is not None:
            raise RuntimeError("the transfer ended before it was in the middle")
        await asyncio.sleep(0.005)


def last_json(output):
    for line in reversed(output.decode("utf-8", "replace").splitlines()):
        if line.lstrip().startswith("{"):
            with suppress(ValueError):
                return json.loads(line)
    return None


def claimed(reply):
    """Whether a sender says that anything is saved, even beside an error. After an interruption that is false."""
    if not isinstance(reply, dict):
        return False
    items = reply.get("items") or []
    if isinstance(items, dict):  # the command counts them
        items = [{"status": status} for status, count in items.get("counts", {}).items() if count]
    return reply.get("state") == "arrived" or any(item.get("status") == "saved" for item in items)


def rust_saved(code, reply):
    return (
        code == 0
        and isinstance(reply, dict)
        and reply.get("ok") is True
        and reply.get("state") == "arrived"
        and reply.get("items", {}).get("counts") == {"saved": 1}
    )


def helper_saved(reply):
    if not isinstance(reply, dict) or reply.get("declined") or reply.get("error"):
        return False
    items = reply.get("items")
    return (
        isinstance(items, list) and len(items) == 1 and isinstance(items[0], dict) and items[0].get("status") == "saved"
    )


def helper_checked(reply):
    if not isinstance(reply, dict) or reply.get("state") not in ("ended", "arrived"):
        return False
    return [item.get("status") for item in reply["items"].values()] == ["saved"]


async def rust_run(program, home, *args):
    async with rust_cli(program, home, *args) as process:
        output, _ = await process.communicate()
        return process.returncode, last_json(output)


async def approve_asked(program, home, server):
    while True:
        raw = await server.stdout.readline()
        if not raw:
            return
        try:
            event = json.loads(raw)
        except ValueError:
            continue
        if event.get("event") != "asked":
            continue
        code, reply = await rust_run(program, home, "approve", "--", event["id"])
        if code or not isinstance(reply, dict) or reply.get("ok") is not True:
            return


@asynccontextmanager
async def rust_receiver(program, home, inbox, invitation):
    async with rust_cli(program, home, "serve", "--local", "--inbox", inbox) as server:
        ready = json.loads(await server.stdout.readline())
        if ready.get("event") != "ready":
            raise RuntimeError("the receiver did not start")
        target = link.parse(ready["link"])
        local = replace(target, addrs=loopback(target.addrs), relays=[], hosts=[])
        invitation.write_text(link.write(local), "utf-8")
        approvals = asyncio.create_task(approve_asked(program, home, server))
        try:
            yield server
        finally:
            approvals.cancel()
            await asyncio.gather(approvals, return_exceptions=True)


@asynccontextmanager
async def python_receiver(home, inbox, invitation, fault="none", silence=3):
    process = await asyncio.create_subprocess_exec(
        sys.executable,
        str(PEER),
        "--home",
        str(home),
        "receive",
        "--inbox",
        str(inbox),
        "--link-file",
        str(invitation),
        "--fault",
        fault,
        "--after",
        str(AFTER),
        "--silence",
        str(silence),
        stdin=asyncio.subprocess.DEVNULL,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL,
    )
    assert process.stdout  # it is a pipe
    try:
        raw = await asyncio.wait_for(process.stdout.readline(), 10)
        ready = json.loads(raw)
        if ready.get("event") != "ready":
            raise RuntimeError("the receiver did not start")
        yield process
    finally:
        if process.returncode is None:
            with suppress(ProcessLookupError):
                process.kill()
        await process.wait()


async def start_python_send(home, invitation, source, delivery, fault="none", rate=0, timeout=12, claim=False):
    arguments = [
        sys.executable,
        str(PEER),
        "--home",
        str(home),
        "send",
        "--link-file",
        str(invitation),
        "--source",
        str(source),
        "--id",
        delivery,
        "--fault",
        fault,
        "--after",
        str(AFTER),
        "--rate",
        str(rate),
        "--timeout",
        str(timeout),
        *(["--claim"] if claim else []),
    ]
    return await asyncio.create_subprocess_exec(
        *arguments,
        stdin=asyncio.subprocess.DEVNULL,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL,
    )


async def finish_python_send(process):
    try:
        output, _ = await asyncio.wait_for(process.communicate(), 18)
    except TimeoutError:
        if process.returncode is None:
            process.kill()
        output, _ = await process.communicate()
    return process.returncode, last_json(output)


async def python_send(home, invitation, source, delivery, timeout=12):
    process = await start_python_send(home, invitation, source, delivery, timeout=timeout)
    return await finish_python_send(process)


def rust_send(program, home, source, invitation, delivery, fault):
    slow = () if fault == "lost-receipt" else ("--max-rate", "128K" if fault == "sender-leaves" else "1M")
    to = ("--to", invitation, "--local", "--protocol", "2", "--id", delivery)
    return rust_cli(program, home, "send", source, *to, "--attempts", "1", "--timeout", "4s", *slow)


async def helper_check(home, invitation, delivery):
    process = await asyncio.create_subprocess_exec(
        sys.executable,
        str(PEER),
        "--home",
        str(home),
        "check",
        "--link-file",
        str(invitation),
        "--id",
        delivery,
        stdin=asyncio.subprocess.DEVNULL,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL,
    )
    output, _ = await asyncio.wait_for(process.communicate(), 18)
    return process.returncode, last_json(output)


async def exchange(program, direction, fault, folder, control=False):
    source = folder / "out" / (secrets.token_hex(8) + ".bin")
    inbox = folder / "in"
    source.parent.mkdir()
    inbox.mkdir()
    source.write_bytes(bytes(range(256)) * (SIZE // 256))
    rust_home, python_home = folder / "rust", folder / "python"
    invitation = folder / "target.link"
    delivery = "trial"
    peer_fault = fault if fault in ("cut", "sender-leaves", "lost-receipt") else "none"
    if direction == "rust-to-python":
        active = python_receiver(python_home, inbox, invitation, peer_fault)
        receiver = await active.__aenter__()
        try:
            async with rust_send(program, rust_home, source, invitation, delivery, fault) as sender:
                if fault == "sender-leaves":
                    # Its time is up in the middle: it closes the connection with code 0 and keeps the delivery.
                    if json.loads(await receiver.stdout.readline()) != {"event": "left", "reason": "closed by peer: 0"}:
                        raise RuntimeError("the sender did not leave with code 0")
                elif peer_fault == "none":
                    await wait_partial(inbox, sender)
                    victim = sender if fault == "kill-sender" else receiver
                    victim.kill()
                    await victim.wait()
                output, _ = await asyncio.wait_for(sender.communicate(), 18)
            initial_saved = claimed(last_json(output))
            initial_file = bool(digests(inbox))
            if fault == "lost-receipt":
                code, reply = await rust_run(program, rust_home, "check", delivery)
                final_saved = code == 0 and isinstance(reply, dict) and reply.get("state") == "arrived"
            else:
                again = ("retry", delivery, "--attempts", "1", "--timeout", "12s")
                if fault == "kill-receiver":
                    await active.__aexit__(None, None, None)
                    active = python_receiver(python_home, inbox, invitation)
                    receiver = await active.__aenter__()
                    # It forgot the delivery, so the command wants a person's yes first (`confirm_copy`).
                    again += ("--accept-copy",)
                code, reply = await rust_run(program, rust_home, *again)
                final_saved = rust_saved(code, reply)
                if fault == "sender-leaves" and not reply.get("resumed_bytes"):
                    raise RuntimeError("the receiver did not keep its part")
        finally:
            await active.__aexit__(None, None, None)
    else:
        active = rust_receiver(program, rust_home, inbox, invitation)
        server = await active.__aenter__()
        try:
            rate = RATE if fault != "lost-receipt" else 0
            sender = await start_python_send(
                python_home, invitation, source, delivery, peer_fault, rate, timeout=5, claim=control
            )
            if fault == "kill-sender":
                await wait_partial(inbox, sender)
                sender.kill()
            elif fault == "kill-receiver":
                await wait_partial(inbox, sender)
                server.kill()
                await server.wait()
                await active.__aexit__(None, None, None)
                active = rust_receiver(program, rust_home, inbox, invitation)
                server = await active.__aenter__()
            _, reply = await finish_python_send(sender)
            initial_saved = claimed(reply)
            initial_file = bool(digests(inbox))
            if fault == "lost-receipt":
                _, reply = await helper_check(python_home, invitation, delivery)
                final_saved = helper_checked(reply)
            else:
                _, reply = await python_send(python_home, invitation, source, delivery)
                final_saved = helper_saved(reply)
        finally:
            await active.__aexit__(None, None, None)
    got = digests(inbox)
    return {
        "initial_saved": initial_saved,
        "initial_file": initial_file,
        "final_saved": final_saved,
        "one_file": len(got) == 1 and "dir" not in got.values(),
        "bytes_match": got == digests(source.parent),
    }


async def run_cell(program, cell, control=False):
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp:
        try:
            async with asyncio.timeout(TIMEOUT):
                evidence = await exchange(program, cell["direction"], cell["fault"], Path(temp), control)
            good = passed(evidence, cell["fault"])
            return evidence | {"status": "pass" if good else "fail"}
        except TimeoutError:
            return {"status": "timeout"}
        except Exception:
            return {"status": "error"}


async def run(program, revision=None, only=None, *, previous=None, control=False):
    # The control is the Python sender: it says "saved" before it sends, so each of its cells must fail.
    selected = [cell for cell in cells(previous) if not control or cell["direction"] == "python-to-rust"]
    if only and only not in {cell["id"] for cell in selected}:
        raise ValueError("choose a cell from the selected matrix")
    report = {
        "scope": "interrupted",
        "kit": kit.VERSION,
        "contract_blake3": kit.contract(),
        "builds": matrix.build_ids(program, revision),
        "os": platform.system(),
        "tested": datetime.now(UTC).date().isoformat(),
        "cells": [],
    }
    if previous:
        report["builds"]["previous"] = matrix.build_ids(previous, None)["rust"]
    for cell in selected:
        record = {
            **cell,
            **identity(cell["direction"]),
            "rerun": COMMAND
            + (' --previous "$PEERDROP_PREVIOUS_CLI"' if cell["build"] == "previous" else "")
            + f" --only {cell['id']}",
            "status": "skipped",
        }
        report["cells"].append(record)
        if only and only != cell["id"]:
            continue
        peer = previous if cell["build"] == "previous" else program
        record.update(await run_cell(peer, cell, control))
        if (
            matrix.executable_digest(peer)
            != report["builds"][cell["build"] if cell["build"] == "previous" else "rust"]["blake3"]
        ):
            raise OSError("peer executable changed during the run")
    selected_cells = [cell for cell in report["cells"] if not only or cell["id"] == only]
    good = all(cell["status"] == "pass" for cell in selected_cells)
    report["verdict"] = ("partial" if only else "pass") if good else "fail"
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--peer", required=True, type=Path)
    parser.add_argument("--previous", type=Path, help="the earlier release executable")
    parser.add_argument("--rust-revision", help="source commit of the current binary, if known")
    parser.add_argument("--only", help="run one cell, leaving the report partial")
    parser.add_argument(
        "--control", action="store_true", help="the Python sender claims saved before it sends, so its cells must fail"
    )
    args = parser.parse_args()
    if args.rust_revision is not None and not re.fullmatch("[a-f0-9]{40}", args.rust_revision):
        parser.error("expected a full lower-case commit hash")
    if not args.peer.is_file():
        parser.error("the peer executable is missing")
    if args.previous is not None and not args.previous.is_file():
        parser.error("the previous peer executable is missing")
    try:
        report = asyncio.run(
            run(
                args.peer.resolve(),
                args.rust_revision,
                args.only,
                previous=args.previous and args.previous.resolve(),
                control=args.control,
            )
        )
    except ValueError as error:
        parser.error(str(error))
    except OSError:
        parser.error("the peer executable changed or could not be read. Rerun with a stable build.")
    print(json.dumps(report, indent=2))
    return int(report["verdict"] != "pass")


if __name__ == "__main__":
    raise SystemExit(main())
