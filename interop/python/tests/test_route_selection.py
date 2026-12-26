"""Offline candidate race for #177. Ticks and concurrency are test choices, not production policy."""

import json
from dataclasses import dataclass

import pytest
from peerdrop_py.v2.route import POLICIES, enforced
from test_fixtures import FOLDER

PAIRS = json.loads((FOLDER / "routes-v2.json").read_text("utf-8"))["pairs"]


@dataclass(frozen=True)
class Candidate:
    name: str
    path: str
    delay: int = 1
    lookup: str | None = None
    peer: str = "expected"
    available: bool = True
    generation: int = 1


def race(one, other, candidates, warm=None, *, generation=1, change=None, capacity=2, timeout=5):
    """One launch per tick. Reject ineligible sources before asking them for an address."""
    own, remote = POLICIES[one], POLICIES[other]
    both = own.both(remote)
    pending, log = {}, []

    def eligible(candidate):
        if candidate.generation != generation:
            return "stale"
        if candidate.lookup and candidate.lookup not in own.public_lookup:
            return "disallowed"
        if not own.control_on(candidate.path) or not own.payload_on(candidate.path):
            return "disallowed"
        if not candidate.available:
            return "unavailable"
        return None

    if warm:
        if not eligible(warm) and warm.peer == "expected" and both.payload_on(warm.path) and both.control_on(warm.path):
            return [(0, "reused", warm.name), (0, "offer", warm.name)]
        log.append((0, "discarded", warm.name))

    queue = iter(candidates)
    for tick in range(len(candidates) * (timeout + 1) + 1):
        if tick == change:
            generation += 1
        for c, start in list(pending.items()):
            if c.generation != generation:
                action = "cancelled"
            elif tick - start >= timeout:
                action = "timeout"
            elif tick - start < c.delay:
                continue
            elif c.peer != "expected":
                action = "identity-mismatch"
            elif not both.control_on(c.path) or not both.payload_on(c.path):
                action = "disallowed"
            else:
                log.append((tick, "authenticated", c.name))
                log.extend((tick, "cancelled", loser.name) for loser in pending if loser != c)
                log.append((tick, "offer", c.name))
                return log
            del pending[c]
            log.append((tick, action, c.name))
        if len(pending) < capacity:
            for c in queue:
                if reason := eligible(c):
                    log.append((tick, reason, c.name))
                    continue
                if c.lookup:
                    log.append((tick, "lookup", c.name))
                log.append((tick, "dial", c.name))
                pending[c] = tick
                break
            else:
                if not pending:
                    return log
    raise AssertionError("attempts outlived the bounded race")


@pytest.mark.parametrize("pair", PAIRS)
def test_every_policy_pair_before_dial_and_after_hello(pair):
    own = POLICIES[pair["one"]]
    for path, permissible in pair["payload_on"].items():
        log = race(pair["one"], pair["other"], [Candidate("route", path)])
        assert any(step == "dial" for _, step, _ in log) == (own.control_on(path) and own.payload_on(path))
        assert (log[-1][1] == "offer") == (permissible and pair["control_on"][path])


def test_only_one_authenticated_winner_and_no_forbidden_lookup():
    routes = [
        Candidate("external", "other_direct", lookup="public"),
        Candidate("relay", "public_relay"),
        Candidate("stuck", "lan_direct", 10),
        Candidate("wrong", "lan_direct", peer="other"),
        Candidate("slow", "lan_direct", 2),
    ]
    log = race("local_only", "auto", routes, warm=Candidate("warm", "lan_direct", generation=0))
    assert log == [
        (0, "discarded", "warm"),
        (0, "disallowed", "external"),
        (0, "disallowed", "relay"),
        (0, "dial", "stuck"),
        (1, "dial", "wrong"),
        (2, "identity-mismatch", "wrong"),
        (2, "dial", "slow"),
        (4, "authenticated", "slow"),
        (4, "cancelled", "stuck"),
        (4, "offer", "slow"),
    ]
    assert race("local_only", "auto", routes, warm=routes[-1]) == [(0, "reused", "slow"), (0, "offer", "slow")]
    # This is a model. The current Python binding cannot provide local_only enforcement.
    with pytest.raises(ValueError):
        enforced("local_only")


def test_a_known_tunnel_hint_does_not_establish_reachability():
    # #116: keep a supplied direct hint, but require an available tunnel and an authenticated peer.
    for up in (False, True):
        log = race("direct_only", "auto", [Candidate("tunnel", "other_direct", available=up)])
        assert log[-1][1] == ("offer" if up else "unavailable")
        assert sum(action == "dial" for _, action, _ in log) == int(up)
    assert race("auto", "auto", [Candidate("relay", "public_relay", delay=9)])[-1] == (5, "timeout", "relay")


def test_network_change_discards_old_work_before_choosing_again():
    log = race(
        "private_only",
        "auto",
        [
            Candidate("old", "other_direct", 1),
            Candidate("stale-wan", "other_direct"),
            Candidate("new", "private_relay", lookup="private", generation=2),
        ],
        change=1,
    )
    assert log == [
        (0, "dial", "old"),
        (1, "cancelled", "old"),
        (1, "stale", "stale-wan"),
        (1, "lookup", "new"),
        (1, "dial", "new"),
        (2, "authenticated", "new"),
        (2, "offer", "new"),
    ]
