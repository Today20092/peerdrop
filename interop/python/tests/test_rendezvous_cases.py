"""Offline proposed rendezvous outcomes. No endpoint or real invitation exists here."""

import asyncio
from pathlib import Path
from types import SimpleNamespace

import pytest
from peerdrop_py.peer import Peer, Store
from peerdrop_py.v2.route import POLICIES

PAGE = Path(__file__).resolve().parents[3] / "docs/protocol/extensions/rendezvous-cases.md"
ROWS = [line.strip("| ").split(" | ") for line in PAGE.read_text("utf-8").splitlines() if line.startswith("| ")][2:]
SERVICES = {"A": "private", "A2": "private", "B": "private", "P": "public"}


class Mailbox:
    def __init__(self, condition):
        self.condition, self.contacts = condition, []

    def query(self, name):
        self.contacts.append(name)
        return {
            "online": "found",
            "restart": "interrupted",
            "outage": "interrupted",
            "expired": "expired",
            "collision": "ambiguous",
            "full": "busy",
            "cancelled-in-flight": "found",  # a late answer which the endpoint must discard
        }[self.condition]


def meet(policy, left, right, mailbox, *, remote=None):
    allowed = POLICIES[policy].both(POLICIES[policy if remote is None else remote])
    if mailbox.condition in ("cancelled", "offline"):
        return "-", mailbox.condition, "-"
    if mailbox.condition == "already-expired":
        return "-", "expired", "-"
    common = set(left.split(",")) & set(right.split(","))
    if "local" in common and allowed.control_on("lan_direct"):
        return "local", "found", "lan_direct"
    name = left.split(",")[0]
    kind = SERVICES.get(name)
    if (
        kind is None
        or name != right.split(",")[0]
        or kind not in allowed.public_lookup
        or kind not in allowed.signaling_relay
    ):
        return "-", "local-only" if "local_only" in (policy, remote) else "no-service", "-"
    outcome = mailbox.query(name)
    if mailbox.condition == "cancelled-in-flight":
        return kind, "cancelled", "-"
    relay = kind + "_relay"
    path = relay if allowed.payload_on(relay) else "other_direct"
    return kind, outcome, path if outcome == "found" and allowed.payload_on(path) else "-"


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
        "busy",
        "interrupted",
        "cancelled",
        "found",
    }


@pytest.mark.parametrize("left", POLICIES)
@pytest.mark.parametrize("right", POLICIES)
def test_the_stricter_policy_applies_before_contact_and_to_the_candidate(left, right):
    pair = {left, right}
    for service, kind in (("A", "private"), ("P", "public")):
        mailbox = Mailbox("online")
        actual = meet(left, service, service, mailbox, remote=right)
        if "local_only" in pair:
            assert actual == ("-", "local-only", "-") and not mailbox.contacts
        elif service == "P" and "private_only" in pair:
            assert actual == ("-", "no-service", "-") and not mailbox.contacts
        else:
            payload = "other_direct" if "direct_only" in pair else kind + "_relay"
            assert actual == (kind, "found", payload) and mailbox.contacts == [service]

    local = Mailbox("online")
    assert meet(left, "A,local", "local,A", local, remote=right) == ("local", "found", "lan_direct")
    assert not local.contacts
