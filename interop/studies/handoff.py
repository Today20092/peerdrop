"""handoff.py - A new, token-free recipient for each local_only trial. See the field checklist for physical runs.

sh interop/studies/isolated.sh handoff "$CLI"
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

from hashlib import file_digest
from ipaddress import ip_address
import json
from pathlib import Path
from subprocess import DEVNULL, PIPE, run
from time import perf_counter_ns

from lab import check_lab, child
from peerdrop_py.v2 import link

POLICY = ("--route-policy", "local_only")
PAYLOAD = bytes(range(256)) * 1024
CLI = "/peerdrop"


def command(home, *args, program=CLI):
    result = run([program, "--home", home, *args], timeout=5, stderr=DEVNULL, stdout=PIPE, check=True)
    reply = json.loads(result.stdout)
    assert reply["ok"]
    return reply


def changed_device(address, source, program):
    """Another device took over the address. A stale verified ID must never get an offer."""
    stale = link.Link(command("old-home", "id", program=program)["peer"], "push", [], [address], None)
    Path("stale").write_text(link.write(stale), encoding="ascii")
    attempt = run(
        [
            program,
            "send",
            source,
            "--home",
            "sender",
            "--to",
            "stale",
            "--id",
            "stale",
            "--protocol",
            "2",
            "--attempts",
            "1",
            "--timeout",
            "2s",
            "--trace-out",
            "stale.jsonl",
            *POLICY,
        ],
        stdout=PIPE,
        stderr=DEVNULL,
        timeout=5,
    )
    result = json.loads(attempt.stdout)
    assert attempt.returncode == 6 and not result["ok"] and result["reason"] == "connection_lost"
    events = {json.loads(line)["event"] for line in Path("stale.jsonl").read_bytes().splitlines()}
    assert {"start", "ended"} <= events
    assert not events.intersection({"offered", "accepted", "progress", "all_sent"})
    print("changed identity refused before offer")


def trial(method, accept, source, expected, *, program=CLI):
    receiver = method + "-home"
    inbox = Path(method + "-inbox")
    inbox.mkdir()
    begin = perf_counter_ns()
    with child(
        "serve",
        "--home",
        receiver,
        "--inbox",
        inbox,
        "--once",
        "--timeout",
        "12s",
        *POLICY,
        program=program,
        stdout=PIPE,
        stderr=DEVNULL,
    ) as server:
        assert server.stdout
        ready = json.loads(server.stdout.readline())
        listening = perf_counter_ns()
        assert ready["event"] == "ready" and ready["ok"]
        # A fresh --inbox server emits a public invitation with no bearer grant.
        target = link.parse(ready["link"])
        assert target.peer == ready["peer"] and target.mode == "push" and target.token is None
        assert not target.hosts and not target.relays and target.addrs
        assert all(ip_address(a.rsplit(":", 1)[0].strip("[]")).is_loopback for a in target.addrs)
        identity = command(receiver, "id", program=program)["peer"]
        if method == "qr":
            invitation = link.qr(target)
            assert invitation and len(invitation.encode()) <= link.QR_BYTES
        else:
            # A typed address supplies only a route. Identity comes from a separate check.
            invitation = link.write(link.Link(identity, "push", [], [target.addrs[0]], None))
        decoded = link.parse(invitation)
        assert decoded.peer == identity and decoded.addrs and decoded.token is None
        assert set(decoded.addrs) <= set(target.addrs)
        if method == "manual":
            changed_device(target.addrs[0], source, program)
            assert not list(inbox.iterdir())
        Path("invite").write_text(invitation, encoding="ascii")
        trace = Path(method + ".jsonl")
        start = perf_counter_ns()
        with child(
            "send",
            source,
            "--home",
            "sender",
            "--to",
            "invite",
            "--id",
            method,
            "--protocol",
            "2",
            "--no-labels",
            "--attempts",
            "1",
            "--timeout",
            "7s",
            "--trace-out",
            trace,
            *POLICY,
            program=program,
            stdout=PIPE,
            stderr=DEVNULL,
        ) as sender:
            question = json.loads(server.stdout.readline())
            prompted = perf_counter_ns()
            assert question["event"] == "asked" and question["peer"] != decoded.peer and len(question["peer"]) == 64
            assert question["items"] == 1 and question["bytes"] == len(expected) and not list(inbox.iterdir())
            command(receiver, "approve" if accept else "decline", question["id"], program=program)
            out, _ = sender.communicate(timeout=10)
            end = perf_counter_ns()
            result = json.loads(out)
            if accept:
                assert sender.returncode == 0 and result["ok"] and result["state"] == "arrived"
                assert result["protocol"] == 2
                assert result["items"]["counts"]["saved"] == 1
                assert (inbox / source.name).read_bytes() == expected
                assert server.wait(timeout=13) == 0
                assert all(json.loads(line).get("event") != "asked" for line in server.stdout)
            else:
                assert sender.returncode and not result["ok"] and result["reason"] == "user_declined"
                assert not list(inbox.iterdir())
        events = [json.loads(line) for line in trace.read_bytes().splitlines()]
        first = next((e["at_ms"] for e in events if e["event"] == "progress" and e["done"] > 0), None)
        assert accept or first is None
        print(
            json.dumps(
                {
                    "method": method,
                    "approved": accept,
                    "verified_bytes": len(expected) if accept else 0,
                    "first_sender_progress_ms": first,
                    "ready_ms": (listening - begin) // 1_000_000,
                    "prompt_ms": (prompted - start) // 1_000_000,
                    "outcome_ms": (end - start) // 1_000_000,
                }
            ),
            flush=True,
        )
    return inbox / source.name if accept else None


if __name__ == "__main__":
    check_lab()
    with open(CLI, "rb") as app:
        print("CLI SHA-256", file_digest(app, "sha256").hexdigest(), flush=True)
    sample = Path("payload.bin")
    sample.write_bytes(PAYLOAD)
    trial("qr", True, sample, PAYLOAD)
    trial("manual", True, sample, PAYLOAD)
    trial("refuse", False, sample, PAYLOAD)
