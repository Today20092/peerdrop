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
FAULTS = ("cut", "kill-sender", "kill-receiver", "lost-receipt")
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


def received(inbox, expected):
    got = digests(inbox) if inbox.exists() else {}
    one = len(got) == 1 and all(value != "dir" for value in got.values())
    return one, got == expected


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
    items = reply.get("items")
    statuses = []
    if isinstance(items, dict):
        statuses = [i.get("status") for i in items.values() if isinstance(i, dict)]
    elif isinstance(items, list):
        statuses = [i.get("status") for i in items if isinstance(i, dict)]
    return bool(statuses) and all(status == "saved" for status in statuses)


def rust_line(output):
    text = output.decode("utf-8", "replace").strip()
    lines = [line for line in text.splitlines() if line.lstrip().startswith("{")]
    try:
        return json.loads(lines[-1]) if lines else None
    except ValueError:
        return None


def helper_line(output):
    text = output.decode("utf-8", "replace")
    for line in reversed(text.splitlines()):
        if line.lstrip().startswith("{"):
            try:
                return json.loads(line)
            except ValueError:
                pass
    return None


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
        async with rust_cli(program, home, "approve", "--", event["id"]) as decision:
            output, _ = await decision.communicate()
        reply = rust_line(output)
        if decision.returncode or not isinstance(reply, dict) or reply.get("ok") is not True:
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


async def start_python_send(home, invitation, source, delivery, fault="none", rate=0, timeout=12):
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
    return process.returncode, helper_line(output)


async def python_send(home, invitation, source, delivery, timeout=12):
    process = await start_python_send(home, invitation, source, delivery, timeout=timeout)
    return await finish_python_send(process)


async def rust_send(program, home, source, invitation, delivery, fault, *, retry=False):
    if retry:
        arguments = ("retry", delivery, "--attempts", "1", "--timeout", "12s")
        if fault == "kill-receiver":
            arguments += ("--accept-copy",)
    else:
        arguments = (
            "send",
            str(source),
            "--to",
            str(invitation),
            "--local",
            "--protocol",
            "2",
            "--id",
            delivery,
            "--attempts",
            "1",
            "--timeout",
            "4s",
        )
        if fault != "lost-receipt":
            arguments += ("--max-rate", "1M")
    async with rust_cli(program, home, *arguments) as process:
        output, _ = await process.communicate()
        return process.returncode, rust_line(output)


async def rust_check(program, home, delivery):
    async with rust_cli(program, home, "check", delivery) as process:
        output, _ = await process.communicate()
        return process.returncode, rust_line(output)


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
    return process.returncode, helper_line(output)


async def exchange(program, direction, fault, folder):
    source = folder / "out" / (secrets.token_hex(8) + ".bin")
    inbox = folder / "in"
    source.parent.mkdir()
    inbox.mkdir()
    source.write_bytes(bytes(range(256)) * (SIZE // 256))
    expected = digests(source.parent)
    rust_home, python_home = folder / "rust", folder / "python"
    invitation = folder / "target.link"
    delivery = "trial"
    if direction == "rust-to-python":
        receiver_fault = fault if fault in ("cut", "lost-receipt") else "none"
        active = python_receiver(python_home, inbox, invitation, receiver_fault)
        receiver = await active.__aenter__()
        try:
            if fault == "kill-sender":
                arguments = (
                    "send",
                    str(source),
                    "--to",
                    str(invitation),
                    "--local",
                    "--protocol",
                    "2",
                    "--id",
                    delivery,
                    "--attempts",
                    "1",
                    "--timeout",
                    "4s",
                    "--max-rate",
                    "1M",
                )
                async with rust_cli(program, rust_home, *arguments) as sender:
                    await wait_partial(inbox, sender)
                    sender.kill()
                    await sender.wait()
                    initial_saved = False
            else:
                async with rust_cli(
                    program,
                    rust_home,
                    "send",
                    str(source),
                    "--to",
                    str(invitation),
                    "--local",
                    "--protocol",
                    "2",
                    "--id",
                    delivery,
                    "--attempts",
                    "1",
                    "--timeout",
                    "4s",
                    *(() if fault == "lost-receipt" else ("--max-rate", "1M")),
                ) as sender:
                    if fault == "kill-receiver":
                        await wait_partial(inbox, sender)
                        receiver.kill()
                        await receiver.wait()
                    output, _ = await asyncio.wait_for(sender.communicate(), 18)
                initial_saved = rust_saved(sender.returncode, rust_line(output))
                if initial_saved:
                    # A saved claim is still checked against the receiver below.
                    pass
            initial_file = received(inbox, expected)[1]
            if fault == "lost-receipt":
                code, reply = await rust_check(program, rust_home, delivery)
                final_saved = code == 0 and isinstance(reply, dict) and reply.get("state") == "arrived"
            else:
                if fault == "kill-receiver":
                    await active.__aexit__(None, None, None)
                    active = python_receiver(python_home, inbox, invitation)
                    receiver = await active.__aenter__()
                code, reply = await rust_send(program, rust_home, source, invitation, delivery, fault, retry=True)
                final_saved = rust_saved(code, reply)
            one_file, bytes_match = received(inbox, expected)
            return {
                "initial_saved": initial_saved,
                "initial_file": initial_file,
                "final_saved": final_saved,
                "one_file": one_file,
                "bytes_match": bytes_match,
            }
        finally:
            await active.__aexit__(None, None, None)
    else:
        sender_fault = fault if fault in ("cut", "lost-receipt") else "none"
        active = rust_receiver(program, rust_home, inbox, invitation)
        server = await active.__aenter__()
        try:
            sender = await start_python_send(
                python_home,
                invitation,
                source,
                delivery,
                sender_fault,
                RATE if fault != "lost-receipt" else 0,
                timeout=5,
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
            code, reply = await finish_python_send(sender)
            initial_saved = helper_saved(reply)
            initial_file = received(inbox, expected)[1]
            if fault == "lost-receipt":
                code, reply = await helper_check(python_home, invitation, delivery)
                final_saved = helper_checked(reply)
            else:
                code, reply = await python_send(python_home, invitation, source, delivery)
                final_saved = helper_saved(reply)
            one_file, bytes_match = received(inbox, expected)
            return {
                "initial_saved": initial_saved,
                "initial_file": initial_file,
                "final_saved": final_saved,
                "one_file": one_file,
                "bytes_match": bytes_match,
            }
        finally:
            await active.__aexit__(None, None, None)


async def run_cell(program, cell, control=False):
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp:
        try:
            async with asyncio.timeout(TIMEOUT):
                evidence = await exchange(program, cell["direction"], cell["fault"], Path(temp))
            if control:
                evidence = evidence | {"initial_saved": True}
            good = passed(evidence, cell["fault"])
            return evidence | {"status": "pass" if good else "fail"}
        except TimeoutError:
            return {"status": "timeout"}
        except Exception:
            return {"status": "error"}


async def run(program, revision=None, only=None, *, previous=None, control=False):
    selected = cells(previous)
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
            "rerun": f"{COMMAND} --only {cell['id']}",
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
    parser.add_argument("--control", action="store_true", help="a broken adapter claims saved after an interruption")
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
