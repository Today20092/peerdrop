"""Evaluate the draft push examples offline. These are predictions, never pair evidence."""

import json

import pytest
from peerdrop_kit.matrix import FILE, ROLES
from peerdrop_py.v2 import capability, link, route

TABLE = json.loads(FILE.with_name("profiles.json").read_text("utf-8"))
EXAMPLES = TABLE["examples"]


def features(peer):
    return set(TABLE["features"] if peer["features"] == "all" else peer["features"])


def predict(a, b, request):
    for peer, side in ((a, "initiator"), (b, "acceptor")):
        if "external" in peer:
            return "select/" + peer["external"]
        if side not in ROLES.get(peer.get("role"), {}).get("sides", []):
            return "stop/role"
    if not set(request.get("requires", [])) <= features(a) & features(b):
        return "stop/feature"
    if request.get("durable") and b.get("storage") != "durable":
        return "stop/storage"
    shared = set(a["bindings"]) & set(b["bindings"])
    if not shared:
        return "stop/binding"
    policies = route.POLICIES[a["policy"]].both(route.POLICIES[b["policy"]])
    for binding, spec in TABLE["bindings"].items():
        if binding in shared:
            paths = set(spec["paths"])
            for peer in (a, b):
                paths.intersection_update(peer.get("paths", paths))
            if any(policies.control_on(p) and policies.payload_on(p) for p in paths):
                return binding
    return "stop/policy"


@pytest.mark.parametrize("pair", TABLE["pairs"])
def test_pairs_in_both_directions(pair):
    a, b = (EXAMPLES[pair[k]] for k in ("a", "b"))
    assert predict(a, b, pair) == pair["ab"]
    assert predict(b, a, pair) == pair["ba"]
    requirement = "durable" if pair.get("durable") else ", ".join(pair.get("requires", [])) or "—"
    row = " | ".join([pair["a"], pair["b"], requirement, pair["ab"], pair["ba"]])
    assert f"| {row} |" in FILE.with_name("profiles.md").read_text("utf-8").splitlines()


def test_existing_roles_and_capabilities_only():
    assert TABLE["id"] == "peerdrop-profiles/1"
    assert set(TABLE["features"]) == set(capability.REGISTRY) == set(TABLE["claims"]["full"]["requires"])
    for peer in EXAMPLES.values():
        if "external" in peer:
            assert TABLE["claims"]["bridge/" + peer["external"]]["selection"] == "explicit"
            continue
        assert peer["role"] in ROLES
        assert set(peer["bindings"]) <= TABLE["bindings"].keys()
        assert features(peer) <= capability.REGISTRY.keys()
        if peer.get("storage") == "handed_off":
            assert features(peer).isdisjoint({"pause", "bao_ranges"})
    assert predict({"role": "unknown"}, EXAMPLES["native"], {}) == "stop/role"
    assert predict({}, EXAMPLES["native"], {}) == "stop/role"
    assert predict(EXAMPLES["native"], EXAMPLES["sink"], {"requires": ["token"]}) == "stop/feature"


def test_an_unknown_hint_does_not_change_a_legacy_invitation():
    base = "peerdrop://v2/" + "ab" * 32 + "?m=push"
    for hints in ("", "&a=127.0.0.1:3000"):
        assert link.parse(base + hints + "&future-binding=example") == link.parse(base + hints)
