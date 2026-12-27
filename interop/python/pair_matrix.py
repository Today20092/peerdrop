"""Focused v2 loopback transfers and offline per-cell comparisons. Pair evidence is independent of role conformance."""

import argparse
import asyncio
import json
import os
import platform
import re
import secrets
import subprocess
import tempfile
import tomllib
from contextlib import asynccontextmanager, suppress
from dataclasses import replace
from datetime import UTC, date, datetime
from pathlib import Path

import kit
import live
from blake3 import blake3
from live import digests
from live_v2 import ends, without_a_token
from peerdrop_kit.script import loopback
from peerdrop_py.peer import Peer
from peerdrop_py.v2 import capability, frames, link
from peerdrop_py.v2.persistent import connect

HERE = Path(__file__).resolve().parent
ARCHIVE = HERE.parent / "clean-room" / "app"
MINIMAL = {
    "clean-room-to-rust": ("minimal-sender", "agent-cli"),
    "rust-to-clean-room": ("agent-cli", "minimal-receiver"),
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


async def minimal_exchange(program, folder, source, inbox, job):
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
                lite.process.stdin.write(b"y\n")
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
            async with cli(program, home, "approve", "--", event["id"]) as decision:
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


async def exchange(program, job):
    direction, case = JOBS.get(job, (job, "file"))
    with tempfile.TemporaryDirectory() as temp:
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
        if job in MINIMAL:
            saved = await minimal_exchange(program, folder, source, inbox, job)
            return {"bytes_match": digests(inbox) == expected, "saved_receipt": saved, "negotiated": []}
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


def delivered(cell, case="file", *, minimal=False):
    features = cell.get("negotiated")
    positive = {"bytes_match", "saved_receipt"}
    negative = {"inbox_empty", "outcome"}
    observed = not negative.intersection(cell) and cell.get("bytes_match") is True and cell.get("saved_receipt") is True
    if minimal:
        return observed and features == []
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


def context_valid(report):
    if not isinstance(report, dict) or type(report.get("version")) is not int:
        return False
    version = report["version"]
    fields = CONTEXT.keys() | {"os", "builds", "contract_blake3", "verdict", "cells"}
    if version == 2:
        fields |= {"tested", "outside_focus"}
    if report.keys() - fields:
        return False
    label = report.get("kit")
    if not isinstance(label, str) or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", label):
        return False
    if version not in (1, 2) or not (CONTEXT | {"version": version, "kit": label}).items() <= report.items():
        return False
    if version == 2:
        try:
            if date.fromisoformat(report["tested"]).isoformat() != report["tested"]:
                return False
        except (TypeError, KeyError, ValueError):
            return False
        outside = report.get("outside_focus")
        if not isinstance(outside, dict) or not outside or not outside.items() <= COVERAGE.items():
            return False
    digest = report.get("contract_blake3")
    if not isinstance(digest, str) or not re.fullmatch("[a-f0-9]{64}", digest):
        return False
    builds = report.get("builds")
    return (
        report.get("os") in ("Windows", "Linux", "Darwin", "FreeBSD")
        and isinstance(builds, dict)
        and builds.keys() == {"python", "rust"}
        and all(valid_build(build, version) for build in builds.values())
    )


def identity(job, version):
    direction, case = JOBS[job]
    sender, receiver = DIRECTIONS[direction]
    fields = {"direction": direction, "sender": sender, "receiver": receiver, "rerun": f"{COMMAND} --only {job}"}
    if version == 2:
        fields.update(id=job, case=case)
    return fields


def observations(report):
    """Only return known job IDs and checked observations, never raw adapter output."""
    if not context_valid(report):
        return {}
    version = report["version"]
    cells = report.get("cells")
    if not isinstance(cells, list) or not all(isinstance(c, dict) for c in cells):
        return {}
    jobs = DIRECTIONS if version == 1 else JOBS
    key = "direction" if version == 1 else "id"
    if any(not isinstance(c.get(key), str) or c[key] not in jobs for c in cells):
        return {}
    result = {}
    for cell in cells:
        job = cell[key]
        status = cell.get("status")
        if job in result or not identity(job, version).items() <= cell.items():
            status = "invalid"
        elif status == "pass":
            fields = identity(job, version).keys() | {
                "status",
                "negotiated",
                "bytes_match",
                "saved_receipt",
                "outcome",
                "inbox_empty",
            }
            if cell.keys() - fields or not delivered(cell, JOBS[job][1]):
                status = "invalid"
        elif status not in ("skipped", "fail", "timeout", "error"):
            status = "invalid"
        result[job] = {"status": status, "negotiated": sorted(cell["negotiated"]) if status == "pass" else []}
    return result


def complete(report, expected):
    observed = observations(report)
    return (
        bool(observed)
        and report["contract_blake3"] == expected
        and observed.keys() == (DIRECTIONS if report["version"] == 1 else JOBS).keys()
        and all(o["status"] == "pass" for o in observed.values())
    )


def current_scope(report):
    return report["kit"] == kit.VERSION and (report["version"] == 1 or report["outside_focus"] == COVERAGE)


def passed(report, expected):
    """A legacy pass covers only its two file transfers."""
    return complete(report, expected) and report.get("verdict") == "pass" and current_scope(report)


def compare(base, candidate, explanations=None):
    current = kit.contract()
    before, after = observations(base), observations(candidate)
    comparable = bool(
        before
        and after
        and current_scope(base)
        and current_scope(candidate)
        and base["os"] == candidate["os"]
        and base["contract_blake3"] == candidate["contract_blake3"] == current
    )
    rows = []
    missing = {"status": "missing", "negotiated": []}
    for job in JOBS:
        old, new = before.get(job, missing), after.get(job, missing)
        lost = sorted(set(old["negotiated"]) - set(new["negotiated"]))
        loss = old["status"] == "pass" and (new["status"] != "pass" or bool(lost))
        note = explanations.get(job) if isinstance(explanations, dict) else None
        rows.append(
            {
                "id": job,
                "base": old["status"],
                "candidate": new["status"],
                "lost_features": lost,
                "lost_claim": loss,
                "needs_explanation": loss and not (isinstance(note, str) and note.strip()),
                "rerun": identity(job, 2)["rerun"],
            }
        )
    ok = (
        comparable
        and passed(base, current)
        and passed(candidate, current)
        and candidate["version"] == 2
        and not any(row["lost_claim"] for row in rows)
    )
    return {
        "comparison_version": 1,
        "comparable": comparable,
        "base_blake3": fingerprint(base),
        "candidate_blake3": fingerprint(candidate),
        "cells": rows,
        "verdict": "pass" if ok else "alert",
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


def build_ids(program, revision, minimal=False):
    root = ARCHIVE if minimal else HERE
    version = tomllib.loads((root / "pyproject.toml").read_text("utf-8"))["project"]["version"]
    digest = executable_digest(program)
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
    return {
        ("clean-room" if minimal else "python"): {
            "version": version,
            "revision": commit if re.fullmatch("[a-f0-9]{40}", commit) else None,
            "blake3": source.hexdigest(),
        },
        "rust": {"version": rust_version(program), "revision": revision, "blake3": digest},
    }


async def run(program, revision=None, only=None, *, minimal=False):
    digest = kit.contract()
    report = {
        **CONTEXT,
        "contract_blake3": digest,
        "builds": build_ids(program, revision, minimal),
        "os": platform.system(),
        "tested": datetime.now(UTC).date().isoformat(),
        "outside_focus": COVERAGE.copy(),
        "cells": [],
    }
    if minimal:
        report.pop("outside_focus")
        report["scope"] = "clean-room"
    for job in MINIMAL if minimal else JOBS:
        if minimal:
            sender, receiver = MINIMAL[job]
            cell = dict(
                id=job,
                direction=job,
                case="file",
                sender=sender,
                receiver=receiver,
                rerun=f"{COMMAND} --clean-room --only {job}",
            )
        else:
            cell = identity(job, 2)
        cell["status"] = "skipped"
        report["cells"].append(cell)
        if only and only != job:
            continue
        try:
            async with asyncio.timeout(45):
                cell.update(await exchange(program, job))
            good = delivered(cell, cell["case"], minimal=minimal)
            cell["status"] = "pass" if good else "fail"
        except TimeoutError:
            cell["status"] = "timeout"
        except Exception:
            # Exception text, stderr and peer replies can contain private paths and invitations.
            cell["status"] = "error"
        if executable_digest(program) != report["builds"]["rust"]["blake3"]:
            raise OSError("peer executable changed during the run")
    if minimal:
        good = {cell["direction"] for cell in report["cells"] if cell["status"] == "pass"} == {
            "clean-room-to-rust",
            "rust-to-clean-room",
        }
    else:
        good = complete(report, digest)
    report["verdict"] = "partial" if only else "pass" if good else "fail"
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--peer", type=Path)
    mode.add_argument("--compare", type=Path, nargs=2, metavar=("BASE", "CANDIDATE"))
    parser.add_argument("--explanations", type=Path, help="private JSON object of lost job IDs to reasons")
    parser.add_argument("--rust-revision", help="source commit of that binary, if known")
    parser.add_argument("--clean-room", action="store_true", help="run the archived minimal peer separately")
    parser.add_argument("--only", choices=JOBS | MINIMAL, help="reproduce a cell, leaving the matrix partial")
    args = parser.parse_args()
    if args.compare:
        if args.only or args.rust_revision or args.clean_room:
            parser.error("choose a live run or an offline comparison")
        try:
            notes = json.loads(args.explanations.read_text("utf-8-sig")) if args.explanations else {}
            base, candidate = (json.loads(path.read_text("utf-8-sig")) for path in args.compare)
        except (ValueError, OSError):
            parser.error("cannot read comparison inputs")
        result = compare(base, candidate, notes)
        print(json.dumps(result, indent=2))
        return int(result["verdict"] != "pass")
    if args.explanations:
        parser.error("--explanations requires --compare")
    if args.only and (args.only in MINIMAL) != args.clean_room:
        parser.error("choose a job from the selected matrix")
    if args.rust_revision is not None and not re.fullmatch("[a-f0-9]{40}", args.rust_revision):
        parser.error("expected a full lower-case commit hash")
    if not args.peer.is_file():
        parser.error("the peer executable is missing")
    if args.clean_room:
        sync = subprocess.run(
            ["uv", "sync", "--frozen", "--inexact"],
            cwd=ARCHIVE,
            capture_output=True,
            env=os.environ | {"UV_PROJECT_ENVIRONMENT": str(ARCHIVE / ".venv")},
        )
        if sync.returncode:
            parser.error("cannot prepare the archived peer with uv sync --frozen")
    try:
        report = asyncio.run(run(args.peer.resolve(), args.rust_revision, args.only, minimal=args.clean_room))
    except OSError:
        parser.error("the peer executable changed or could not be read. Rerun with a stable build.")
    print(json.dumps(report, indent=2))
    return int(report["verdict"] != "pass")


if __name__ == "__main__":
    raise SystemExit(main())
