"""The private host's real jobs. Each outgoing delivery owns one persistent CLI home."""

import asyncio
import json
import os
import re
import secrets
import tempfile
from pathlib import Path

from pair_matrix import cli
from peerdrop_py.peer import Peer
from peerdrop_py.v2 import link
from peerdrop_py.v2.pair import probe

FIELDS = {
    "discover": set(),
    "probe": {"peer", "port"},
    "send": {"source", "link", "delivery"},
    "fetch": {"into", "link", "delivery"},
    "receive": {"into", "advertise"},
    "check": {"delivery"},
    "retry": {"delivery", "attempt"},
}
OPERATIONS = [*FIELDS, "pause"]
COMMANDS = "discover send fetch serve pending approve decline list check retry pause cancel".split()


def require(condition):
    if not condition:
        raise ValueError


def path(value):
    require(isinstance(value, str) and Path(value).is_absolute() and value.strip() == value)
    require(not any(word in value.lower() for word in ("pdt_", "pdt%5f", "peerdrop:", "\0", "\n", "\r")))
    return Path(value)


def validate(request):
    op = request.get("op")
    require(isinstance(op, str) and op in FIELDS and set(request) == FIELDS[op] | {"op", "job"})
    for field in ("source", "into", "link"):
        if field in request:
            file = path(request[field])
            require(field == "into" or file.is_file())
    if "delivery" in request:
        key = request["delivery"]
        require(isinstance(key, str) and re.fullmatch("[a-z][a-z0-9-]{0,47}", key))
    if op == "receive":
        require(request["advertise"] is True)
    if op == "retry":
        require(type(request["attempt"]) is int and 2 <= request["attempt"] <= 999999)
    if op == "probe":
        require(isinstance(request["peer"], str) and re.fullmatch("[a-f0-9]{64}", request["peer"]))
        require(type(request["port"]) is int and 1 <= request["port"] <= 65535)


async def line(process):
    row = json.loads(await process.stdout.readline())
    require(type(row["v"]) is int and row["v"] == 1 and type(row["ok"]) is bool)
    return row


async def call(program, home, *args):
    async with cli(program, home, *args) as process:
        row = await line(process)
        require(not await process.stdout.read(1))
        code = await process.wait()
        require(row["ok"] == (code == 0))
        return row | {"exit": code}


def terminal(reply):
    """Never treat a stop acknowledgement, a path or an exit code alone as a receipt."""
    result = {k: reply[k] for k in ("exit", "reason", "state", "recovery") if k in reply}
    counts = reply.get("items", {}).get("counts", {})
    if counts:
        result["counts"] = counts
    if reply["ok"] and reply.get("state") == "arrived":
        if counts.get("saved") and set(counts) == {"saved"}:
            outcome = "saved"
        elif counts.get("received") and set(counts) <= {"saved", "received"}:
            outcome = "received"
        else:
            outcome = "arrived" if not counts else "unconfirmed"
    elif reply.get("reason") == "user_declined":
        outcome = "declined"
    elif reply.get("reason") == "paused":
        outcome = "paused"
    elif reply.get("reason") == "cancelled":
        outcome = "cancelled"
    elif reply.get("state") == "partial" and reply.get("exit") != 4:
        outcome = "partial"
    else:
        outcome = {4: "unconfirmed", 5: "partial", 7: "cancelled"}.get(reply.get("exit"), "failed")
    if outcome in ("declined", "cancelled") or counts.get("skipped"):
        result.pop("recovery", None)
    elif outcome == "unconfirmed" and result.get("recovery") == "retry" and "state" not in result:
        result["recovery"] = "check"
    return result | {"outcome": outcome}


async def inspect_peer(request):
    with tempfile.TemporaryDirectory() as folder:
        peer = await Peer.open(Path(folder) / "probe")
        try:
            target = link.Link(request["peer"], "push", [], [f"127.0.0.1:{request['port']}"], None)
            profile = await probe(peer, target)
            return {"outcome": "refused"} if profile is None else {"outcome": "profile", "claims": profile}
        finally:
            await peer.endpoint.close()


async def receive(program, request, notify, decision):
    # A fresh identity cannot silently approve through an existing grant or pairing.
    with tempfile.TemporaryDirectory() as folder:
        home = Path(folder) / "receiver"
        args = ("serve", "--local", "--port", "0", "--once", "--timeout", "45s", "--inbox", request["into"])
        async with cli(program, home, *args) as server:
            ready = await line(server)
            require(ready.get("event") == "ready" and ready["tokens"] == 0)
            target = link.parse(ready["link"])
            port = int(target.addrs[0].rpartition(":")[2])
            notify("listening", peer=target.peer, port=port)
            asked = await line(server)
            require(asked.get("event") == "asked" and asked.get("can_select") and 1 <= asked["items"] <= 5)
            question = asked["id"]
            require(re.fullmatch("[0-9a-f]{32}", question))
            pending = await call(program, home, "pending", "--id", question)
            require(pending["ok"] and pending["id"] == question and pending["total"] == asked["items"])
            names = [i["path"] for i in pending["entries"]]
            require(len(names) == asked["items"] and len(set(names)) == len(names))
            require(
                all(
                    isinstance(n, str) and n and "pdt_" not in n.lower() and "peerdrop:" not in n.lower() for n in names
                )
            )
            # Leave space for per-item status in the final frame, before anyone can approve.
            require(len(json.dumps(names)) <= 640)
            prompt = secrets.token_hex(12)
            notify("offered", prompt=prompt, peer=asked["peer"], items=names, bytes=asked["bytes"])
            selected = await decision
            if not selected:
                reply = await call(program, home, "decline", "--", question)
                require(reply["ok"] and reply["answer"] == "decline")
                return {"outcome": "declined", "reason": "user_declined", "prompt": prompt}
            reply = await call(program, home, "approve", *("--item=" + n for n in selected), "--", question)
            require(reply["ok"] and reply["answer"] == "approve" and reply["items"] == len(selected))
            notify("accepted", prompt=prompt, selected=selected)
            begun = await line(server)
            require(begun["event"] == "receiving" and begun["peer"] == asked["peer"])
            ended = await line(server)
            require(ended["event"] == "received" and ended["peer"] == begun["peer"] and ended["id"] == begun["id"])
            result = terminal(ended)
            # With at most five offered paths the CLI lists every exception to delivery.
            missing = {e["path"]: e["status"] for e in ended["items"].get("not_arrived", [])}
            saved = [n for n in selected if n not in missing]
            if len(saved) == result.get("counts", {}).get("saved", 0):
                for name in saved:
                    notify("committed", item=name)
            if missing and missing.keys() <= set(names):
                result["not_arrived"] = missing
            stopped = await line(server)
            require(stopped["event"] == "stopped")
            await server.wait()
            return result


def retry_allowed(record, checked):
    return (
        record["outcome"] in {"unknown", "unconfirmed", "connection_lost", "timeout", "items_failed", "paused"}
        and record.get("recovery") in ("check", "retry")
        and not record.get("skipped")
        and checked.get("id") == record["id"]
        and checked.get("recovery") == "retry"
        and checked.get("state") in ("unknown", "not_arrived", "partial")
        and checked.get("exit") in (4, 5)
        and not checked.get("reason")
        and not checked.get("skipped")
    )


async def execute(program, home, request, notify, decision, active):
    op = request["op"]
    description = await call(program, home, "describe")
    require(
        description["ok"] and {"peerdrop " + c for c in COMMANDS} <= {c["command"] for c in description["commands"]}
    )
    require({"check", "retry", "confirm_copy"} <= description["recovery_actions"].keys())
    if op == "probe":
        return await inspect_peer(request)
    if op == "discover":
        found = await call(program, home, "discover", "--time", "1s")
        if not found["ok"]:
            return terminal(found)
        peers = found["peers"]
        for peer in peers[:32]:
            notify("peer", peer=peer["id"], protocol=peer["protocol"])
        return {"outcome": "discovered", "more": max(0, len(peers) - 32)}
    if op == "receive":
        return await receive(program, request, notify, decision)

    key = request["delivery"]
    listed = await call(program, home, "list", "--limit", "2")
    require(listed["ok"])
    records = listed["transfers"]
    if op in ("send", "fetch"):
        if records:
            return {"outcome": "failed", "reason": "id_in_use"}
        args = [op, "--local", "--id", key, "--attempts", "1", "--timeout", "40s"]
        if op == "send":
            args.extend(["--protocol", "2", "--to", request["link"], "--", request["source"]])
        else:
            args.extend(["--from", request["link"], "--into", request["into"]])
    else:
        if len(records) != 1 or records[0]["id"] != key or records[0]["local"] is not True:
            return {"outcome": "failed", "reason": "not_found"}
        record = records[0]
        if record["outcome"] in ("user_declined", "cancelled"):
            return {
                "outcome": "declined" if record["outcome"] == "user_declined" else "cancelled",
                "reason": record["outcome"],
            }
        checked = await call(program, home, "check", "--", key)
        require(checked.get("id", key) == key and (not checked["ok"] or checked.get("id") == key))
        safe = retry_allowed(record, checked)
        if op == "check" or not safe:
            result = terminal(checked)
            if not safe and result.get("recovery") == "retry":
                del result["recovery"]
            return result
        args = ["retry", "--attempts", "1", "--timeout", "40s", "--", key]
    active.set()
    notify("running")
    reply = await call(program, home, *args)
    require(reply.get("id", key) == key and (not reply["ok"] or reply.get("id") == key))
    return terminal(reply)


async def operate(program, request, read, emit):
    validate(request)
    home = path(os.getenv("PEERDROP_HOME"))
    job = request["job"]
    decision = asyncio.get_running_loop().create_future()
    active = asyncio.Event()
    offer = None

    def notify(event, **fields):
        nonlocal offer
        emit(event, job=job, **fields)
        if event == "offered":
            offer = fields

    async def work():
        try:
            async with asyncio.timeout(45):
                return await execute(program, home, request, notify, decision, active)
        except Exception:
            if offer and decision.cancelled():
                return {"outcome": "failed", "reason": "no_answer"}
            return {
                "outcome": "unconfirmed" if active.is_set() or decision.done() else "failed",
                "reason": "peer_error",
            }

    notify(
        "started",
        attempt=request.get("attempt", 1),
        **({"delivery": request["delivery"]} if "delivery" in request else {}),
    )
    running = asyncio.create_task(work())
    incoming = asyncio.create_task(asyncio.to_thread(read))
    invalid = False
    try:
        while True:
            done, _ = await asyncio.wait((running, incoming), return_when=asyncio.FIRST_COMPLETED)
            if running in done or decision.cancelled():
                break
            message = incoming.result()
            if message is None or message == {"op": "shutdown"}:
                if not decision.done():
                    running.cancel()
                break
            require(message.get("job") == job)
            command = message.get("op")
            if command in ("pause", "cancel") and set(message) == {"op", "job"}:
                require(active.is_set() or command == "cancel")
                notify(command + "_requested")
                if active.is_set():
                    # A failed stop helper cannot replace the original CLI's terminal reply.
                    try:
                        async with asyncio.timeout(12):
                            flag = "paused" if command == "pause" else "cancelled"
                            while not running.done():
                                reply = await call(program, home, command, "--", request["delivery"])
                                # A retry can still be starting when the stop sees an idle record.
                                if request["op"] != "retry" or not reply["ok"] or reply[flag] is not False:
                                    break
                                await asyncio.sleep(0.05)
                    except (TimeoutError, OSError, ValueError, KeyError):
                        pass
                elif not decision.done():
                    running.cancel()
                incoming = asyncio.create_task(asyncio.to_thread(read))
                break
            if command != "consent" or not offer or decision.done():
                raise ValueError
            require(set(message) <= {"op", "job", "prompt", "accept", "selected"})
            require(message.get("prompt") == offer["prompt"] and type(message.get("accept")) is bool)
            selected = message.get("selected", offer["items"])
            require(isinstance(selected, list) and selected and all(n in offer["items"] for n in selected))
            require(len(set(selected)) == len(selected) and (message["accept"] or "selected" not in message))
            decision.set_result(selected if message["accept"] else None)
            incoming = asyncio.create_task(asyncio.to_thread(read))
    except (ValueError, RecursionError):
        invalid = True
        if not decision.done() and not active.is_set():
            running.cancel()
    finally:
        await asyncio.gather(running, return_exceptions=True)
    if running.cancelled():
        if invalid:
            result = {"outcome": "failed", "reason": "invalid_request"}
        else:
            result = {"outcome": "unconfirmed" if active.is_set() else "cancelled"}
    else:
        result = running.result()
    try:
        notify("ended", **result)
    except ValueError:
        notify("ended", outcome="unconfirmed", reason="frame_too_large")
    if invalid:
        raise ValueError
    last = await incoming
    if offer and decision.cancelled() and last and last.get("op") == "consent":
        require(last.get("job") == job and last.get("prompt") == offer["prompt"])
        return read()
    # A stop can cross a receipt already written to stdout.
    if last in ({"op": "cancel", "job": job}, {"op": "pause", "job": job}):
        return read()
    return last
