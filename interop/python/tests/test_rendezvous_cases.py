"""Offline proposed rendezvous outcomes. No endpoint or real invitation exists here."""

import asyncio
from pathlib import Path
from types import SimpleNamespace

import pytest
from peerdrop_py.peer import Peer, Store
from peerdrop_py.v2.route import POLICIES

PAGE = Path(__file__).resolve().parents[3] / "docs/protocol/extensions/rendezvous-cases.md"
ROWS = [line.strip("| ").split(" | ") for line in PAGE.read_text("utf-8").splitlines() if line.startswith("| ")][2:]
SERVICES = {"A": "private", "B": "private", "P": "public"}


class Mailbox:
    def __init__(self, condition):
        self.condition, self.contacts = condition, []

    def query(self, name):
        self.contacts.append(name)
        return {"online": "found", "restart": "interrupted", "expired": "expired", "collision": "ambiguous"}[
            self.condition
        ]


def meet(policy, left, right, mailbox):
    allowed = POLICIES[policy]
    if mailbox.condition in ("cancelled", "offline"):
        return "-", mailbox.condition, "-"
    common = set(left.split(",")) & set(right.split(","))
    if "local" in common and allowed.control_on("lan_direct"):
        return "local", "found", "lan_direct"
    for name, kind in SERVICES.items():
        if name not in common or kind not in allowed.public_lookup or kind not in allowed.signaling_relay:
            continue
        outcome = mailbox.query(name)
        relay = kind + "_relay"
        path = relay if allowed.payload_on(relay) else "other_direct"
        return kind, outcome, path if outcome == "found" and allowed.payload_on(path) else "-"
    return "-", "local-only" if policy == "local_only" else "no-service", "-"


@pytest.mark.parametrize("row", ROWS)
def test_meeting_is_only_a_candidate(row, tmp_path):
    policy, left, right, state, contact, signaling, result, payload = row
    mailbox = Mailbox(state)
    assert meet(policy, left, right, mailbox) == (signaling, result, payload)
    assert mailbox.contacts == ([] if contact == "-" else [contact])
    if policy == "local_only":
        assert not mailbox.contacts
    if policy == "private_only":
        assert "P" not in mailbox.contacts
    if result == "found":
        assert POLICIES[policy].payload_on(payload)
        endpoint = SimpleNamespace(id=lambda: SimpleNamespace(to_bytes=lambda: bytes(32)))
        receiver = Peer(endpoint, Store(tmp_path))
        receiver.contacts_only = True
        assert not asyncio.run(receiver.open_to("candidate", object(), within=0))


def test_proposal_keeps_failure_and_policy_cases():
    assert {row[0] for row in ROWS} == set(POLICIES)
    assert {row[6] for row in ROWS} == {
        "local-only",
        "no-service",
        "offline",
        "expired",
        "ambiguous",
        "interrupted",
        "cancelled",
        "found",
    }
