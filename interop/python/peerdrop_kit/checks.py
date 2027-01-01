"""Every check that the kit can run. A new case in a v2 fixture file that is read here, or a new
scenario, is a new check by itself: then name it at its rule in rules-v2.json."""

import json
import re
from typing import NamedTuple

from .script import FOLDER, SCENARIOS_V2


class Check(NamedTuple):
    id: str
    side: str | None  # what the peer plays; None if it only computes something
    section: str
    scenario: dict | None = None
    vector: dict | None = None  # kind, input, expected
    durable: bool = False  # it is about files that outlast the peer's process
    experiment: str | None = None  # only for a peer whose `describe` lists it among `experiments`


def load(name):
    return json.loads((FOLDER / f"{name}-v2.json").read_text("utf-8"))


def slug(name):
    return re.sub(r"[^a-z0-9]+", "_", name.lower()).strip("_")


CONTROL, LIMITS = load("control"), load("limits")
TRANSFER = "0194f1c2-8a7b-7e10-9c3d-123456789abc"  # the one in every message of control-v2.json
CAPABILITIES = ["pause", "bao_ranges", "paged_manifest", "token", "fetch", "delivery"]
TEXT, BIG = {"text": "hello"}, {"pattern": 300_000}
BROKEN = {"on": "a", "closed": 1}


def say(type, on="a", **fields):
    return {"on": on, "say": {"type": type, **fields}}


def hear(type, on="a", **fields):
    return {"on": on, "hear": {"type": type, **fields}}


def hello(capabilities=(), on="a", limits=None):
    more = {"challenge": "5f" * 32} if "token" in capabilities else {}
    limits = limits or {k: v["ceiling"] for k, v in LIMITS["table"].items() if not v["optional"]}
    return say(
        "hello", on, protocol=2, capabilities=list(capabilities), limits=limits,
        route_policy="auto", **more,
    )  # fmt: skip


def meet(capabilities=(), on="a"):
    return [{"on": on, "connect": True}, hello(capabilities, on), hear("hello", on)]


def file(path="a.txt", size=5, id="1"):
    return {"id": id, "kind": "file", "path": path, "size": size}


def offer(*items, on="a", t=TRANSFER, **more):
    return say("offer", on, transfer_id=t, items=list(items), **more)


def stream(content=TEXT, on="a", t=TRANSFER, item="1", **more):
    return {"on": on, "stream": {"transfer_id": t, "item": item, "content": content, **more}}


def start(answer, send="a.txt"):
    return [{"start": {"send": [send]}}, hear("hello"), answer]


OFFERED = hear("offer", transfer_id="$t", items=[{"id": "$i", "path": "a.txt"}])


def acceptor(id, section, *steps, durable=False, experiment=None, **setup):
    scenario = {"role": "acceptor", "setup": setup, "steps": list(steps)}
    return Check(id, "acceptor", section, scenario, durable=durable, experiment=experiment)


def initiator(id, section, *steps):
    files = {"a.txt": TEXT, "empty": {"text": ""}}
    scenario = {"role": "initiator", "setup": {"files": files}, "steps": list(steps)}
    return Check(id, "initiator", section, scenario)


def broken_messages():
    """`malformed` of control-v2.json, each where its type could come."""
    for case in CONTROL["malformed"] + [c for c in CONTROL["semantic"] if c["message"]["type"] == "offer"]:
        message: dict = case["message"]
        name, type = slug(case["name"]), message.get("type")
        said = {"on": "a", "say": message}
        if type == "hello":
            section = "§4.1"
            yield acceptor(f"malformed.acceptor.{name}", section, {"on": "a", "connect": True}, said, BROKEN)
            yield initiator(f"malformed.initiator.{name}", section, *start(said), BROKEN)
            continue
        section = "§3.3"
        if type in (None, "later", "offer", "fetch"):
            yield acceptor(f"malformed.acceptor.{name}", section, *meet(CAPABILITIES), said, BROKEN)
        elif type in ("progress", "pause", "cancel"):
            taken = [offer(file()), hear("accept", transfer_id=TRANSFER)]
            yield acceptor(f"malformed.acceptor.{name}", section, *meet(CAPABILITIES), *taken, said, BROKEN)
        if type in ("offer", "fetch", "delivery_status"):
            continue  # nothing that a sender could hear now
        # The peer chose the ids.
        if message.get("transfer_id") == TRANSFER:
            message = {**message, "transfer_id": "$t"}
        if isinstance(message.get("items"), list):
            ids = [i | {"id": "$i"} if i.get("id") == "1" else i for i in message["items"]]
            message = {**message, "items": ids}
        said = {"on": "a", "say": message}
        yield initiator(f"malformed.initiator.{name}", section, *start(hello(CAPABILITIES)), OFFERED, said, BROKEN)


def raw_frames():
    for case in CONTROL["raw"]:
        raw, name = {"on": "a", "raw": case["frame_hex"]}, slug(case["name"])
        yield acceptor(f"raw.acceptor.{name}", "§3.2", *meet(), raw, BROKEN)
        yield initiator(f"raw.initiator.{name}", "§3.2", *start(hello()), OFFERED, raw, BROKEN)


def good_messages():
    """A good `hello` gets one back. A good offer gets a no from the person, and no close."""
    for case in CONTROL["valid"]:
        message, name = case["message"], slug(case["name"])
        said = {"on": "a", "say": message}
        if message["type"] == "hello" and message["route_policy"] == "auto":
            yield acceptor(f"hello.acceptor.{name}", "§4.1", {"on": "a", "connect": True}, said, hear("hello"))
        if message["type"] == "offer" and message.get("page_index") is None:
            caps = ["token"] if message.get("auth") else []
            answer = hear("decline", transfer_id=message["transfer_id"])
            yield acceptor(f"offer.acceptor.{name}", "§6.1", *meet(caps), said, answer, person="no")


def not_negotiated():
    """Those that an acceptor can hear. A fetch with a proof has two reasons to fail, and is left out."""
    for number, case in enumerate(CONTROL["not_negotiated"], 1):
        message, capability = case["message"], case["capability"]
        type = message["type"]
        if type in ("accept", "complete", "range_request") or (type, capability) == ("fetch", "token"):
            continue
        before = [offer(file()), hear("accept")] if type in ("pause", "cancel") else []
        token = case["result"] == "token_invalid"
        end = hear("decline", reason="token_invalid") if token else BROKEN
        steps = *meet(), *before, {"on": "a", "say": message}, end
        if capability.startswith("x-"):
            # A peer without the experiment ignores its fields by the core rules (§11.4).
            yield acceptor(f"experiment.unagreed.acceptor.{number}_{capability}", "§4.3", *steps, experiment=capability)
        else:
            yield acceptor(f"unagreed.acceptor.{number}_{capability}", "§4.3", *steps)


def limits():
    for case in LIMITS["boundaries"]:
        name, said = slug(case["name"]), hello(limits=case["limits"])
        good = case["valid"]
        yield acceptor(
            f"limits.acceptor.{name}", "§4.5", {"on": "a", "connect": True}, said, hear("hello") if good else BROKEN
        )
        # An empty file is under every cap.
        yield initiator(f"limits.initiator.{name}", "§4.5", *start(said, "empty"), hear("offer") if good else BROKEN)


def paths():
    fixture = load("paths")
    for number, path in enumerate(fixture["refused"], 1):
        bad = file(path, id="2")
        results = [{"id": "1", "status": "saved"}, {"id": "2", "status": "skipped"}]
        yield acceptor(
            f"paths.refused_{number}", "§6.3", *meet(), offer(file(), bad),
            hear("accept", items=[{"id": "1"}]), stream(), hear("complete", items=results),
            {"files": {"a.txt": TEXT}},
        )  # fmt: skip
    for number, pair in enumerate(fixture["contradictions"], 1):
        items = [
            file(path, id=str(n)) if kind == "file" else {"id": str(n), "kind": kind, "path": path}
            for n, (kind, path) in enumerate(pair, 1)
        ]
        yield acceptor(
            f"paths.contradiction_{number}", "§6.3", *meet(), offer(*items), hear("decline", reason="manifest_invalid")
        )
    for number, pair in enumerate(fixture["same_place"] + fixture["file_and_folder"], 1):
        items = [file(path, id=str(n)) for n, path in enumerate(pair, 1)]
        yield acceptor(
            f"paths.same_place_{number}",
            "§6.3",
            *meet(),
            offer(*items),
            {"on": "a", "kept_apart": {"transfer_id": TRANSFER, "contents": {"1": TEXT, "2": {"text": "other"}}}},
        )


def own_conversations():
    """What only a peer in a process of its own can show."""
    experiments = {"on": "a", "no_experiments": True}
    yield acceptor("experiments.acceptor", "§4.4", *meet(CAPABILITIES), experiments)
    yield initiator("experiments.initiator", "§4.4", {"start": {"send": ["a.txt"]}}, hear("hello"), experiments)
    fits = {"on": "a", "fits_storage": True}
    yield acceptor("storage.acceptor", "§4.3", *meet(CAPABILITIES), fits)
    yield initiator("storage.initiator", "§4.3", {"start": {"send": ["a.txt"]}}, hear("hello"), fits)
    saved = [offer(file()), hear("accept"), stream(), hear("complete", items=[{"id": "1", "status": "saved"}])]
    first, again = {"a.txt": TEXT}, {"text": "other"}
    yield acceptor(
        "files.a_taken_name", "§9.2", *meet(), *saved, *meet(on="a2"),
        offer(file(), on="a2", t="again"), {"on": "a2", "hear": {"type": "*"}},
        stream(again, on="a2", t="again"), {"on": "a2", "settled": True}, {"has_file": first},
    )  # fmt: skip
    yield acceptor(
        "recovery.a_saved_file_is_there_after_a_crash", "§9.3", *meet(), *saved,
        {"restart": True}, {"files": first}, durable=True,
    )  # fmt: skip
    yield acceptor(
        "recovery.a_partial_file_is_used_after_a_crash", "§7.2", *meet(),
        offer(file("big", 300_000), delivery_id="d1"), hear("accept"),
        stream(BIG, send=200_000, end="open"), {"unfinished": 100_000}, {"restart": True},
        {"parts_kept": True}, *meet(on="a2"), offer(file("big", 300_000), on="a2", t="again", delivery_id="d1"),
        {"on": "a2", "goes_on": {"transfer_id": "again", "content": BIG}},
        hear("complete", on="a2", items=[{"id": "1", "status": "saved"}]),
        {"files": {"big": BIG}}, durable=True,
    )  # fmt: skip


def tokens():
    """Limits of a token that `scenarios-v2.json` leaves out, because an issuer need not offer them."""

    def check(name, *steps, **limits):
        token = {"grant": "push", "target": "in", **limits}
        return acceptor(f"tokens.{name}", "§8.4", *steps, unknown_peers="refuse", tokens={"token": token})

    def proved(on, t, content=TEXT, size=5):
        auth = {"$prove": {"token": "token", "operation": "offer", "transfer_id": t}}
        return offer(file(size=size), on=on, t=t, auth=auth), content

    def taken(on, t, *what):
        said, content = proved(on, t, *what)
        saved = hear("complete", on, transfer_id=t, items=[{"id": "1", "status": "saved"}])
        return [said, hear("accept", on, transfer_id=t), stream(content, on, t), saved]

    def refused(on, t, reason, *what):
        return [proved(on, t, *what)[0], hear("decline", on, transfer_id=t, reason=reason)]

    meets, again = lambda on: meet(["token"], on), {"restart": True}
    yield check(
        "only_its_peer",
        *meets("a"),
        *refused("a", "t1", "token_invalid"),
        *meets("b"),
        *taken("b", "t2"),
        {"file_count": 1},
        peer="b",
    )
    # Another peer never learns that the token was good, and its own peer does (§8.3).
    yield check(
        "another_peer_after_its_expiry",
        *meets("a"),
        *refused("a", "t1", "token_invalid"),
        *meets("b"),
        *refused("b", "t2", "token_expired"),
        {"file_count": 0},
        peer="b",
        expired=True,
    )
    yield check(
        "only_the_first_peer",
        *meets("a"),
        *taken("a", "t1"),
        again,
        *meets("b"),
        *refused("b", "t2", "token_invalid"),
        *meets("a2"),
        *taken("a2", "t3"),
        {"file_count": 2},
        first_peer=True,
    )
    # 5 of 8 bytes are spent, so 5 more are too many, and 3 fit exactly.
    three = {"text": "abc"}, 3
    yield check(
        "bytes",
        *meets("a"),
        *taken("a", "t1"),
        again,
        *meets("a2"),
        *refused("a2", "t2", "token_used_up"),
        *taken("a2", "t3", *three),
        {"file_count": 2},
        max_total_bytes=8,
    )


def vectors():
    """What a peer computes. An adapter answers `vector` with the same, or cannot show it."""

    def vector(kind, name, section, input, expected):
        return Check(
            f"vector.{kind}.{name}", None, section, vector={"kind": kind, "input": input, "expected": expected}
        )

    wrong = {"invalid": True}
    links, proofs = load("links"), load("tokens")
    for number, case in enumerate(links["valid"], 1):
        read = {k: v for k, v in case.items() if k not in ("link", "name")}
        yield vector("link", f"valid_{number}", "§10.1", {"link": case["link"]}, read)
    for case in links["invalid"]:
        yield vector("link", slug(case["name"]), "§10.1", {"link": case["link"]}, wrong)
    for number, case in enumerate(links["routes"], 1):
        input = {k: case[k] for k in ("link", "policy")}
        hints = {k: case[k] for k in ("relays", "addrs", "hosts")}
        yield vector("link_hints", f"{number}_{case['policy']}", "§10.1", input, hints)
    for case in load("fingerprints")["cases"]:
        yield vector(
            "fingerprint",
            case["peer_id"][:8],
            "§8.1",
            {"peer_id": case["peer_id"]},
            {"fingerprint": case["fingerprint"]},
        )
    for case in load("routes")["pairs"]:
        pair = {k: case[k] for k in ("one", "other")}
        yield vector(
            "route",
            "_".join(pair.values()),
            "§5.2",
            pair,
            {k: case[k] for k in ("permissions", "control_on", "payload_on")},
        )
    for case in load("hello")["labels"]:
        yield vector("labels", slug(case["name"]), "§4.1", {"sent": case["sent"]}, case["show"])
    for case in load("manifests")["valid"]:
        yield vector(
            "snapshot",
            slug(case["name"]),
            "§6.5",
            {"items": case["items"]},
            {"snapshot_blake3": case["snapshot_blake3"]},
        )
    yield vector("token", "id", "§8.2", {"token": proofs["token"]}, {"token_id": proofs["token_id"]})
    for number, token in enumerate(proofs["not_tokens"], 1):
        yield vector("token", f"not_{number}", "§8.2", {"token": token}, wrong)
    for number, case in enumerate(proofs["proofs"], 1):
        input = {k: v for k, v in case.items() if k != "mac"}
        yield vector("proof", str(number), "§8.3", {"token": proofs["token"], **input}, {"mac": case["mac"]})
    for case in load("preview")["pictures"]:
        input = {k: v for k, v in case.items() if k in ("hex", "pad_to")}
        wanted = {"kind": "preview", "input": input, "expected": case["expected"]}
        yield Check(f"experiment.preview.{slug(case['name'])}", None, "§11.5", vector=wanted, experiment="x-preview")
    for case in load("text-intent")["texts"]:
        input = {k: v for k, v in case.items() if k in ("item", "hex", "fill_to")}
        wanted = {"kind": "text_intent", "input": input, "expected": {"action": case["action"]}}
        yield Check(
            f"experiment.text_intent.{slug(case['name'])}", None, "§11.10", vector=wanted, experiment="x-text-intent"
        )
    metadata = load("metadata")
    for valid, cases in (False, metadata["malformed_items"]), (True, metadata["well_formed_items"]):
        for case in cases:
            wanted = {"kind": "metadata_item", "input": {"item": case["item"]}, "expected": {"valid": valid}}
            name = "x-exec-mode" if "x-exec" in case["item"] else "x-symlink"
            yield Check(f"experiment.metadata.{slug(case['name'])}", None, "§11.4", vector=wanted, experiment=name)
    relays = load("relay-list")

    def relay(kind, case, input, expected):
        wanted = {"kind": kind, "input": input, "expected": expected}
        id = f"experiment.relay_list.{kind.removeprefix('relay_')}.{slug(case['name'])}"
        return Check(id, None, "§11.8", vector=wanted, experiment="x-relay-list")

    for case in relays["entries"]:
        reads = {k: case["reads"][k] for k in ("key", "url", "signed", "expires")} if case["valid"] else {}
        yield relay(
            "relay_entry", case, {"entry": case["entry"], "now": case["now"]}, {"valid": case["valid"], **reads}
        )
    for case in relays["merges"]:
        # Its copies in the order given, and in reverse: a peer gives the same list.
        for way, copies in (("", case["copies"]), ("_reversed", case["copies"][::-1])):
            named = {"name": case["name"] + way}
            yield relay("relay_merge", named, {"copies": copies, "now": case["now"]}, {"entries": case["result"]})
    for case in relays["copies"]:
        if "text" in case:  # the long ones are for a peer's own tests
            expected = {"refused": True} if case.get("refused") else {"entries": case["entries"]}
            yield relay("relay_copy", case, {"text": case["text"], "now": case["now"]}, expected)
    holds = load("hold")

    def hold(kind, case, *keys, expected):
        wanted = {"kind": kind, "input": {k: case[k] for k in keys}, "expected": expected}
        id = f"experiment.hold.{kind.removeprefix('hold_')}.{slug(case['name'])}"
        return Check(id, None, "§11.11", vector=wanted, experiment="x-peerdrop-hold")

    fields = (
        "permission_id",
        "recipient",
        "sender",
        "holder",
        "max_sealed_bytes",
        "signed_ms",
        "expires_at_ms",
        "seal_key",
    )
    for case in holds["permissions"]:
        reads = {"permission": {k: case["reads"][k] for k in fields if k in case["reads"]}} if case["valid"] else {}
        yield hold("hold_permission", case, "recipient", "statement", expected={"valid": case["valid"], **reads})
    for case in holds["placements"]:
        yield hold("hold_placement", case, "recipient", "statement", "placement", expected={"allows": case["allows"]})
    for case in holds["results"]:
        yield hold("hold_result", case, "held", "statement", expected={"outcome": case["outcome"]})
    recipient, sender = (holds["keys"][name]["peer_id"] for name in ("recipient", "sender"))
    sealed = holds["sealing"]
    reservation = sealed["reservation"]
    proof = dict(
        recipient=recipient,
        sender=sender,
        reservation=reservation,
        evidence={k: sealed[k] for k in ("proof", "envelope")},
        size=reservation["sealed_bytes"],
        digest=sealed["sealed_blake3"],
    )
    for name, change in (
        ("as reserved", {}),
        ("different upload", dict(reservation=reservation | {"upload_id": "other"})),
        ("short file", dict(size=reservation["sealed_bytes"] - 1)),
        ("different digest", dict(digest="00" * 32)),
    ):
        yield hold("hold_proof", {"name": name, **proof, **change}, *proof, expected={"valid": not change})
    for kind, cases in holds["upload_frames"].items():
        for index, message in enumerate(cases):
            case = {"name": f"{kind} {index}", "message": message}
            yield hold("hold_frame", case, "message", expected={"valid": kind != "malformed"})
    for case in holds["conversations"]:
        steps = [{k: step[k] for k in ("message", "now_ms")} for step in case["steps"]]
        input = {"name": case["name"], "recipient": recipient, "sender": sender, "steps": steps}
        expected = {"replies": [step["reply"] for step in case["steps"]], "usable": case["usable"]}
        yield hold("hold_conversation", input, "recipient", "sender", "steps", expected=expected)
    for case in holds["rooms"]:
        steps = [{k: v for k, v in step.items() if k != "reply"} for step in case["steps"]]
        input = {"name": case["name"], "holder": holds["keys"]["holder"]["peer_id"], "known": sender}
        input |= {"totals": case["totals"], "steps": steps}
        expected = {"replies": [step["reply"] for step in case["steps"]]}
        yield hold("hold_room", input, "holder", "known", "totals", "steps", expected=expected)
    for case in holds["uploads"]:
        steps = [{k: v for k, v in step.items() if k != "reply"} for step in case["steps"]]
        input = case | {"holder": holds["keys"]["holder"]["peer_id"], "known": sender, "steps": steps}
        input |= {"sealed_hex": holds["upload_sealed_hex"]}
        keys = ("holder", "known", "totals", "sealed_hex", "steps", *(["needs"] if "needs" in case else []))
        expected = {"replies": [step["reply"] for step in case["steps"]]}
        yield hold("hold_upload", input, *keys, expected=expected)
    for case in holds["pickups"]:
        steps = [{k: v for k, v in step.items() if k != "reply"} for step in case["steps"]]
        input = case | {"seed": holds["keys"]["recipient"]["secret_seed"], "steps": steps}
        expected = {"replies": [step["reply"] for step in case["steps"]]}
        yield hold("hold_pickup", input, "seed", "live", "auto", "known", "blocked", "steps", expected=expected)


def scenarios():
    for s in SCENARIOS_V2:
        yield Check(f"scenario.{s['name']}", s["role"], s["rule"], s)


ALL = [
    check
    for group in (scenarios, broken_messages, raw_frames, good_messages, not_negotiated, limits, paths, own_conversations, tokens, vectors)
    for check in group()
]  # fmt: skip
