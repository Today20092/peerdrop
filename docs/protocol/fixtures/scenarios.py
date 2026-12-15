# /// script
# requires-python = ">=3.11"
# ///
"""Writes scenarios.json: conversations that a PeerDrop peer must hold its side of.

    uv run docs/protocol/fixtures/scenarios.py

docs/protocol/conformance.md says what each step means.
"""

import json
import pathlib

FOLDER = pathlib.Path(__file__).parent
ALL = ["text", "resume", "fetch", "token", "delivery"]
TEXT = {"text": "hello"}
BIG = {"pattern": 300_000}

scenarios = []


def scenario(name, role, case, rule, steps, **setup):
    flat = []
    for step in steps:
        flat.extend(step if isinstance(step, list) else [step])
    scenarios.append({"name": name, "role": role, "case": case, "rule": rule, "setup": setup, "steps": flat})


def acceptor(name, case, rule, *steps, **setup):
    scenario(name, "acceptor", case, rule, steps, **setup)


def initiator(name, case, rule, *steps, **setup):
    scenario(name, "initiator", case, rule, steps, **setup)


# Steps. `on` names the connection: its first letter is the peer.


def connect(on="a"):
    return {"on": on, "connect": True}


def say(type, on="a", **fields):
    return {"on": on, "say": {"type": type, **fields}}


def hear(type, on="a", **fields):
    return {"on": on, "hear": {"type": type, **fields}}


def closed(on="a", code=True):
    """The end of the control stream. Over v2, `code` is what the connection closed with."""
    return {"on": on, "closed": code}


def hang_up(on="a"):
    return {"on": on, "hang_up": True}


def greet(on="a", caps=ALL, challenge="*"):
    """Both sides of the greeting, with the script as initiator."""
    hello = say("hello", on, protocol=1, app="script", device_name="script", device_kind="cli", capabilities=caps)
    return [hello, hear("hello", on, protocol=1, challenge=challenge)]


def meet(on="a", **kw):
    return [connect(on), *greet(on, **kw)]


def file(id, path, size=5, **more):
    return {"id": id, "kind": "file", "path": path, "size": size, **more}


def prove(token="T", operation="offer", **more):
    """By default on the latest challenge this connection was given."""
    return {"$prove": {"token": token, "operation": operation, **more}}


def offer(*items, t="t1", d="d1", on="a", auth=None):
    more = {"auth": auth} if auth else {}
    return say("offer", on, protocol=1, transfer_id=t, delivery_id=d, items=list(items), **more)


def accept(*ids, t="t1", on="a"):
    # `null`: the field is absent.
    return hear("accept", on, transfer_id=t, items=[{"id": i, "offset": None} for i in ids])


def stream(item, content=TEXT, t="t1", on="a", **more):
    return {"on": on, "stream": {"transfer_id": t, "item": item, "content": content, **more}}


def end(status, reason=None):
    return {"status": status, "reason": reason}


def complete(t="t1", on="a", **results):
    items = [{"id": k.lstrip("_"), **(end(v) if isinstance(v, str) else v)} for k, v in results.items()]
    return hear("complete", on, transfer_id=t, items=items)


def decline(reason, on="a", **more):
    return hear("decline", on, reason=reason, **more)


def check(state, items=None, d="d1", on="a"):
    return [say("delivery_check", on, delivery_id=d), hear("delivery_status", on, delivery_id=d, state=state, items=items)]


def files(**names):
    """Every finished file of the implementation, and no other. Waits for it."""
    return {"files": {k.replace("__", "/"): v for k, v in names.items()}}


def saved(ids="1"):
    return [{"id": i, "status": "saved"} for i in ids]


PUSH = {"T": {"grant": "push", "target": "in"}}
ONE = {"T": {"grant": "push", "target": "in", "max_uses": 1}}
PULL = {"T": {"grant": "pull", "target": "album"}}
ALBUM = {"album": {"files": {"a.txt": TEXT}}}
NOT_RECEIVED = end("failed", "not_received")
A = file("1", "a.txt")
B = file("2", "b.txt")
IN_A = {"files": {"a.txt": TEXT}}

# --- 7. Negotiation

acceptor("an_offer_without_a_greeting", 7, "§2.3", connect(), offer(A), accept("1"), stream("1"), complete(_1="saved"), IN_A)
acceptor(
    "nothing_resumes_without_a_greeting", 7, "§2.3",
    meet(), offer(file("1", "big", 300_000)), accept("1"),
    stream("1", BIG, send=250_000, end="open"), {"unfinished": 1}, hang_up(),
    connect("a2"), offer(file("1", "big", 300_000), t="t2", on="a2"), accept("1", t="t2", on="a2"),
    stream("1", BIG, t="t2", on="a2"), complete(t="t2", on="a2", _1="saved"), {"files": {"big": BIG}},
)
acceptor(
    "a_sender_without_resume_is_asked_for_everything", 7, "§2.2",
    meet(), offer(file("1", "big", 300_000)), accept("1"),
    stream("1", BIG, send=250_000, end="open"), {"unfinished": 1}, hang_up(),
    meet("a2", caps=["delivery"]), offer(file("1", "big", 300_000), t="t2", on="a2"), accept("1", t="t2", on="a2"),
    stream("1", BIG, t="t2", on="a2"), complete(t="t2", on="a2", _1="saved"), {"files": {"big": BIG}},
)
acceptor(
    "a_cut_file_goes_on_where_it_stopped", 2, "§3.2",
    meet(), offer(file("1", "big", 300_000)), accept("1"),
    stream("1", BIG, send=250_000, end="open"), {"unfinished": 1}, hang_up(),
    meet("a2"), offer(file("1", "big", 300_000), t="t2", on="a2"),
    hear("accept", "a2", transfer_id="t2", items=[{"id": "1", "offset": "$offset", "prefix_blake3": {"$digest_of": BIG, "length": "$offset"}}]),
    stream("1", BIG, t="t2", on="a2", offset="$offset"), complete(t="t2", on="a2", _1="saved"), {"files": {"big": BIG}},
)
acceptor(
    "a_sender_may_start_over_instead_of_resuming", 2, "§3.2",
    meet(), offer(file("1", "big", 300_000)), accept("1"),
    stream("1", BIG, send=250_000, end="open"), {"unfinished": 1}, hang_up(),
    meet("a2"), offer(file("1", "big", 300_000), t="t2", on="a2"),
    hear("accept", "a2", transfer_id="t2", items=[{"id": "1", "offset": "*"}]),
    stream("1", BIG, t="t2", on="a2"), complete(t="t2", on="a2", _1="saved"), {"files": {"big": BIG}},
)
acceptor("a_fetch_before_the_greeting", 7, "§2.3", connect(), say("fetch", protocol=1), closed(), share=ALBUM)
acceptor("a_check_before_the_greeting", 7, "§2.3", connect(), say("delivery_check", delivery_id="d1"), closed())
acceptor("an_unknown_message", 7, "§2.3", meet(), say("teleport"), closed())
acceptor("another_protocol_version", 7, "§2.3", connect(), say("hello", protocol=99, capabilities=[]), decline("unsupported"))
acceptor(
    "an_unknown_kind_is_left_out", 7, "§2.3",
    meet(), offer({"id": "9", "kind": "hologram", "path": "h"}), decline("unsupported", transfer_id="t1"),
    offer({"id": "9", "kind": "hologram", "path": "h"}, A, t="t2", d="d2"), accept("1", t="t2"), stream("1", t="t2"),
    complete(t="t2", _9="skipped", _1="saved"), IN_A,
)
acceptor(
    "ending_the_control_stream_early_ends_the_transfer", 7, "§3.1",
    meet(), offer(A), accept("1"), {"on": "a", "finish": True}, closed(), {"files": {}},
)

# --- 5. Strangers and paths

acceptor("a_stranger_is_refused", 5, "§3.5", meet(), offer(A), decline("unauthorized"), {"files": {}}, unknown_peers="refuse")
acceptor("a_private_peer_hides_its_profile", 5, "§3.2", connect(), say("probe"), hear("refused", reason="not_discoverable"), unknown_peers="refuse")
acceptor(
    "a_private_peer_greets_without_a_name", 5, "§3.2",
    connect(), say("hello", protocol=1, capabilities=ALL),
    hear("hello", protocol=1, app=None, device_name=None, device_kind=None), unknown_peers="refuse",
)
acceptor("a_visible_peer_answers_a_probe", 5, "§3.2", connect(), say("probe"), hear("profile", protocol=1, app="*", device_name="*", capabilities="*"))
acceptor(
    "a_path_out_of_the_folder_is_left_out", 3, "§3.5",
    meet(), offer(file("1", "../a.txt"), file("2", "/b.txt"), file("3", "c.txt"), auth=prove()), accept("3"), stream("3"),
    complete(_1="skipped", _2="skipped", _3="saved"), {"files": {"in/c.txt": TEXT}}, tokens=PUSH,
)
acceptor(
    "a_taken_name_is_never_written_over", 5, "§3.5",
    meet(), offer(A), accept("1"), stream("1"), complete(_1="saved"), hang_up(),
    meet("a2"), offer(file("1", "a.txt", 3), d="d2", on="a2"), accept("1", on="a2"), stream("1", {"text": "new"}, on="a2"),
    complete(on="a2", _1="saved"), {"file_count": 2}, {"has_file": {"a.txt": TEXT}},
)

# --- 8. Deliveries

acceptor(
    "complete_is_lost_and_the_delivery_is_found", 8, "§3.7",
    meet(), offer(A), accept("1"), stream("1"), IN_A, hang_up(),
    meet("a2"), check("ended", saved(), on="a2"),
    offer(A, t="t2", on="a2"), complete(t="t2", on="a2", _1="saved"), IN_A, {"asked": 1},
)
acceptor(
    "only_the_failed_item_is_sent_again", 8, "§3.7",
    meet(), offer(A, B), accept("1", "2"), stream("1"), stream("2", send=2, end="reset"),
    complete(_1="saved", _2=NOT_RECEIVED), hang_up(),
    meet("a2"), check("ended", [*saved(), {"id": "2", **NOT_RECEIVED}], on="a2"),
    offer(A, B, t="t2", on="a2"), hear("accept", "a2", items=[{"id": "2"}]), stream("2", t="t2", on="a2"),
    complete(t="t2", on="a2", _1="saved", _2="saved"), {"files": {"a.txt": TEXT, "b.txt": TEXT}},
)
acceptor(
    "a_retry_may_offer_only_the_failed_item", 8, "§3.7",
    meet(), offer(A, B), accept("1", "2"), stream("1"), stream("2", end="reset", send=0), complete(_1="saved", _2=NOT_RECEIVED), hang_up(),
    meet("a2"), offer(B, t="t2", on="a2"), accept("2", t="t2", on="a2"), stream("2", t="t2", on="a2"),
    complete(t="t2", on="a2", _2="saved"), hang_up("a2"),
    meet("a3"), check("ended", saved("12"), on="a3"), {"files": {"a.txt": TEXT, "b.txt": TEXT}},
)
acceptor(
    "a_changed_item_is_another_delivery", 8, "§3.7",
    meet(), offer(A), accept("1"), stream("1"), complete(_1="saved"), hang_up(),
    meet("a2"), offer(file("1", "a.txt", 6), t="t2", on="a2"), decline("delivery_conflict", "a2"),
    offer(file("1", "a.txt", 5, modified_ms=1), t="t3", on="a2"), decline("delivery_conflict", "a2"),
    offer(A, B, t="t4", on="a2"), decline("delivery_conflict", "a2"), IN_A,
)
acceptor(
    "another_peer_learns_nothing", 8, "§3.7",
    meet(), offer(A), accept("1"), stream("1"), complete(_1="saved"), hang_up(),
    meet("b"), check("unknown", on="b"),
)
acceptor(
    "a_forgotten_delivery_is_unknown", 8, "§3.7",
    meet(), offer(A), accept("1"), stream("1"), complete(_1="saved"), hang_up(), {"forget": True},
    meet("a2"), check("unknown", on="a2"),
)
acceptor(
    "a_delivery_stays_with_its_folder", 8, "§3.7",
    meet(), offer(A, auth=prove()), accept("1"), stream("1"), complete(_1="saved"), hang_up(),
    meet("a2"), offer(A, t="t2", on="a2", auth=prove("U")), decline("delivery_conflict", "a2"), {"files": {"in/a.txt": TEXT}},
    tokens={**PUSH, "U": {"grant": "push", "target": "other"}},
)
acceptor(
    "no_token_is_another_target", 8, "§3.7",
    meet(), offer(A, auth=prove()), accept("1"), stream("1"), complete(_1="saved"), hang_up(),
    meet("a2"), offer(A, t="t2", on="a2"), decline("delivery_conflict", "a2"), tokens=PUSH,
)
acceptor(
    "a_newer_token_for_the_folder_goes_on", 8, "§3.7",
    meet(), offer(A, B, auth=prove()), accept("1", "2"), stream("1"), stream("2", end="reset", send=0), complete(_1="saved", _2=NOT_RECEIVED), hang_up(),
    {"revoke": "T"},
    meet("a2"), offer(A, B, t="t2", on="a2", auth=prove("U")), accept("2", t="t2", on="a2"), stream("2", t="t2", on="a2"),
    complete(t="t2", on="a2", _1="saved", _2="saved"), {"files": {"in/a.txt": TEXT, "in/b.txt": TEXT}},
    tokens={**PUSH, "U": {"grant": "push", "target": "in"}},
)
acceptor(
    "nothing_left_to_take_says_how_each_item_ended", 8, "§3.7",
    meet(), offer(file("1", "../a.txt"), B), accept("2"), stream("2"), complete(_1="skipped", _2="saved"), hang_up(),
    meet("a2"), offer(file("1", "../a.txt"), B, t="t2", on="a2"), complete(t="t2", on="a2", _1="skipped", _2="saved"), {"files": {"b.txt": TEXT}},
)
acceptor(
    "two_attempts_at_once_save_one_copy", 8, "§3.7",
    meet(), offer(A), {"asked": 1}, meet("a2"), offer(A, t="t2", on="a2"), {"person": "yes"},
    accept("1"), stream("1"), complete(_1="saved"), hang_up(),
    complete(t="t2", on="a2", _1="saved"), IN_A, {"asked": 1}, person="waits",
)
acceptor(
    "a_receiver_that_crashed_takes_the_retry", 8, "§3.7",
    meet(), offer(A, file("2", "big", 300_000)), accept("1", "2"), stream("1"), {"has_file": {"a.txt": TEXT}},
    {"restart": True},
    meet("a2"), offer(A, file("2", "big", 300_000), t="t2", on="a2"), hear("accept", "a2", transfer_id="t2", items=[{"id": "2"}]),
    stream("2", BIG, t="t2", on="a2"), complete(t="t2", on="a2", _1="saved", _2="saved"), {"files": {"a.txt": TEXT, "big": BIG}},
)
FETCH = say("fetch", protocol=1, auth=prove(operation="fetch"))


def shared(on="a", d="$d", t="$t", items=None):
    return hear("offer", on, protocol=1, transfer_id=t, delivery_id=d, items=items or [{"id": "$i", "kind": "file", "path": "a.txt", "size": 5}])


TAKE = [
    say("accept", transfer_id="$t", items=[{"id": "$i"}]),
    {"on": "a", "receive": {"transfer_id": "$t", "item": "$i", "content": TEXT}},
]
acceptor(
    "a_share_is_fetched_again_by_its_id", 8, "§3.7",
    meet(), FETCH, shared(), TAKE, hang_up(),
    meet("a2"), check("unknown", d="$d", on="a2"),
    say("fetch", "a2", protocol=1, auth=prove(operation="fetch"), delivery_id="$d"), shared("a2", t="$t2"),
    say("complete", "a2", transfer_id="$t2", items=[{"id": "$i", "status": "saved"}]), closed("a2"),
    tokens={"T": {**PULL["T"], "max_uses": 1}}, share=ALBUM,
)

# --- 9. Results and cancel

acceptor(
    "a_reset_before_the_header_still_gets_a_result", 9, "§3.3",
    meet(), offer(A, B), accept("1", "2"), stream("1", end="reset", before_header=True), stream("2"),
    complete(_1=NOT_RECEIVED, _2="saved"), {"files": {"b.txt": TEXT}},
)
acceptor(
    "a_second_stream_for_one_file_counts", 9, "§3.3",
    meet(), offer(A, B), accept("1", "2"), stream("1"), stream("1"), complete(_1="saved", _2=NOT_RECEIVED), IN_A,
)
acceptor("a_wrong_trailer", 2, "§3.3", meet(), offer(A), accept("1"), stream("1", trailer="wrong"), complete(_1=end("failed", "hash_mismatch")), {"files": {}})
acceptor(
    "a_digest_the_offer_gave_is_checked", 2, "§3.3",
    meet(), offer(file("1", "a.txt", blake3="00" * 32)), accept("1"), stream("1"), complete(_1=end("failed", "hash_mismatch")), {"files": {}},
)
acceptor("flags_that_are_not_zero", 2, "§3.3", meet(), offer(A), accept("1"), stream("1", flags=1), complete(_1=NOT_RECEIVED), {"files": {}})
acceptor("a_body_length_that_disagrees", 11, "§3.6", meet(), offer(A), accept("1"), stream("1", body_len=4), complete(_1=NOT_RECEIVED), {"files": {}})
acceptor(
    "a_cancel_before_the_answer", 9, "§3.2",
    meet(), offer(A), {"asked": 1}, say("cancel", transfer_id="t1", reason="user_cancelled"), closed(), {"files": {}}, person="waits",
)
acceptor(
    "a_cancel_overtaken_by_its_reset", 9, "§3.2",
    meet(), offer(file("1", "big", 300_000)), accept("1"), stream("1", BIG, send=250_000, end="open"), {"unfinished": 1},
    {"on": "a", "reset": True}, say("cancel", transfer_id="t1"), complete(_1={"status": "*"}), hang_up(), {"unfinished": 0}, {"files": {}},
)
acceptor(
    "a_cancel_keeps_what_is_saved", 9, "§3.2",
    meet(), offer(A, B), accept("1", "2"), stream("1"), IN_A, say("cancel", transfer_id="t1"),
    complete(_1="saved", _2="cancelled"), IN_A, hang_up(), meet("a2"), check("ended", [*saved(), {"id": "2", "status": "cancelled"}], on="a2"),
)
acceptor(
    "a_cancel_after_the_last_save_changes_nothing", 9, "§3.2",
    meet(), offer(A), accept("1"), stream("1"), complete(_1="saved"), say("cancel", transfer_id="t1"), hang_up(),
    meet("a2"), check("ended", saved(), on="a2"), IN_A,
)
acceptor(
    "the_receiver_cancels", 9, "§3.2",
    meet(), offer(A, B), accept("1", "2"), stream("1"), IN_A, {"person": "cancels"},
    hear("cancel", transfer_id="t1"), complete(_1="saved", _2="cancelled"), IN_A,
)
acceptor(
    "folders_and_texts_need_no_stream", 9, "§3.2",
    meet(), offer({"id": "1", "kind": "dir", "path": "empty"}, {"id": "2", "kind": "text", "text": "a note"}), accept("1", "2"),
    complete(_1="saved", _2="saved"),
)
acceptor(
    "a_length_nobody_knew", 2, "§3.3",
    meet(), offer(file("1", "big", None)), accept("1"), stream("1", BIG, body_len="unknown"), complete(_1="saved"), {"files": {"big": BIG}},
)

# --- 3 and 10. Tokens

BAD = decline("token_invalid", transfer_id="t1")
OUT = file("1", "../x")  # A good proof gets as far as the items, of which none can be taken.
GOOD = decline("unsupported", transfer_id="t1")
acceptor("a_proof_without_a_greeting", 3, "§3.4", connect(), offer(OUT, auth={"token_id": "0" * 16, "mac": "0" * 64}), BAD, tokens=PUSH)
acceptor("a_proof_on_a_spent_challenge", 3, "§3.4", meet(), offer(OUT, auth=prove()), GOOD, offer(OUT, auth=prove()), BAD, tokens=PUSH)
acceptor(
    "a_wrong_proof_spends_the_challenge", 3, "§3.4",
    meet(), offer(OUT, auth=prove(operation="fetch")), BAD, offer(OUT, auth=prove()), BAD, greet(), offer(OUT, auth=prove()), GOOD, tokens=PUSH,
)
acceptor("a_proof_from_another_session", 3, "§3.4", meet(challenge="$first"), meet("a2"), offer(OUT, on="a2", auth=prove(challenge="$first")), decline("token_invalid", "a2"), tokens=PUSH)
acceptor("a_proof_with_swapped_peers", 3, "§3.4", meet(), offer(OUT, auth=prove(swapped=True)), BAD, tokens=PUSH)
acceptor("a_proof_of_another_peer", 3, "§3.4", meet(), offer(OUT, auth=prove(holder="b")), BAD, tokens=PUSH)
acceptor("a_badly_formed_proof", 3, "§3.4", meet(), offer(OUT, auth={"token_id": "no", "mac": "no"}), BAD, tokens=PUSH)
acceptor("a_push_token_does_not_fetch", 3, "§3.4", meet(), FETCH, decline("token_invalid", transfer_id=None), tokens=PUSH, share=ALBUM)
acceptor("a_pull_token_does_not_push", 3, "§3.4", meet(), offer(OUT, auth=prove()), BAD, tokens=PULL, share=ALBUM)
acceptor("an_expired_token", 3, "§3.4", meet(), offer(OUT, auth=prove()), decline("token_expired"), tokens={"T": {**PUSH["T"], "expired": True}})
acceptor("a_revoked_token", 3, "§3.4", meet(), {"revoke": "T"}, offer(OUT, auth=prove()), BAD, tokens=PUSH)
acceptor(
    "revoking_stops_what_runs", 3, "§3.4",
    meet(), offer(A, B, auth=prove()), accept("1", "2"), stream("1"), {"files": {"in/a.txt": TEXT}}, {"revoke": "T"},
    hear("cancel", transfer_id="t1"), complete(_1="saved", _2="cancelled"), {"files": {"in/a.txt": TEXT}}, tokens=PUSH,
)
acceptor(
    "revoking_ends_an_offer_that_waits", 3, "§3.4",
    meet(), offer(A, auth=prove()), {"asked": 1}, {"revoke": "T"}, decline("token_invalid"), {"person": "yes"}, {"files": {}}, tokens=PUSH, person="waits",
)
acceptor(
    "two_race_for_one_use", 10, "§3.4",
    meet(), offer(A, auth=prove()), {"asked": 1},
    meet("b"), offer(A, d="d2", on="b", auth=prove()), decline("busy", "b"),
    {"person": "yes"}, accept("1"), stream("1"), complete(_1="saved"),
    greet("b"), offer(A, d="d2", on="b", auth=prove()), decline("token_used_up", "b"),
    {"files": {"in/a.txt": TEXT}}, tokens=ONE, person="waits",
)
acceptor(
    "a_declined_offer_gives_the_use_back", 10, "§3.4",
    meet(), offer(A, auth=prove()), decline("user_declined"), {"person": "yes"},
    greet(), offer(A, t="t2", d="d2", auth=prove()), accept("1", t="t2"), stream("1", t="t2"), complete(t="t2", _1="saved"),
    tokens=ONE, person="no",
)
acceptor(
    "a_spent_use_goes_on_and_saves_once", 10, "§3.4",
    meet(), offer(A, auth=prove()), accept("1"), stream("1"), complete(_1="saved"), hang_up(), {"restart": True},
    meet("a2", caps=[]), offer(A, t="t2", on="a2", auth=prove()), complete(t="t2", on="a2", _1="saved"), hang_up("a2"),
    meet("a3"), offer(B, t="t3", on="a3", auth=prove()), decline("delivery_conflict", "a3"),
    meet("b"), offer(A, t="t4", on="b", auth=prove()), decline("token_used_up", "b"),
    {"files": {"in/a.txt": TEXT}}, tokens=ONE,
)
NOTE = {"album": {"files": {"a.txt": TEXT}, "text": "a note"}}
BOTH = [{"id": "$i", "kind": "file", "path": "a.txt"}, {"id": "$n", "kind": "text", "text": "a note"}]
acceptor(
    "a_text_whose_offer_was_lost_is_offered_again", 10, "§3.4",
    meet(), FETCH, shared(items=BOTH), hang_up(),
    meet("a2"), say("fetch", "a2", protocol=1, auth=prove(operation="fetch")), shared("a2", t="$t2", items=BOTH),
    say("accept", "a2", transfer_id="$t2", items=[{"id": "$i"}, {"id": "$n"}]),
    {"on": "a2", "receive": {"transfer_id": "$t2", "item": "$i", "content": TEXT}},
    say("complete", "a2", transfer_id="$t2", items=[{"id": "$i", "status": "saved"}, {"id": "$n", "status": "saved"}]), closed("a2"),
    meet("a3"), say("fetch", "a3", protocol=1, auth=prove(operation="fetch")), decline("token_used_up", "a3"),
    tokens={"T": {**PULL["T"], "max_uses": 1}}, share=NOTE,
)
acceptor(
    "a_declined_text_stays_spent", 10, "§3.4",
    meet(), FETCH, shared(items=BOTH), say("decline", transfer_id="$t", reason="user_declined"), closed(),
    meet("a2"), say("fetch", "a2", protocol=1, auth=prove(operation="fetch")), decline("token_used_up", "a2"),
    tokens={"T": {**PULL["T"], "max_uses": 1}}, share=NOTE,
)
acceptor(
    "a_holder_that_never_confirms_gets_one_delivery", 10, "§3.4",
    meet(), FETCH, shared(), TAKE, hang_up(),
    meet("a2"), say("fetch", "a2", protocol=1, auth=prove(operation="fetch")), decline("token_used_up", "a2"),
    tokens={"T": {**PULL["T"], "max_uses": 1}}, share=ALBUM,
)

# --- 11. Storage

for name, size, outcome in [("below", 99, "saved"), ("at", 100, "saved"), ("above", 101, "too_large")]:
    content = {"pattern": size}
    known = [offer(file("1", "a", size)), accept("1"), stream("1", content), complete(_1="saved")]
    if outcome != "saved":
        known = [offer(file("1", "a", size)), decline("too_large")]
    result = outcome if outcome == "saved" else end("failed", outcome)
    unknown = [offer(file("1", "a", None)), accept("1"), stream("1", content, body_len="unknown"), complete(_1=result)]
    left = {"files": {"a": content} if outcome == "saved" else {}}
    acceptor(f"a_known_size_{name}_the_limit", 11, "§3.6", meet(), *known, left, max_bytes=100)
    acceptor(f"an_unknown_size_{name}_the_limit", 11, "§3.6", meet(), *unknown, left, max_bytes=100)

# --- The connecting side

C = "5f" * 32


def start(caps=ALL, challenge=C, **what):
    """The implementation connects and greets; the script answers."""
    hello = say("hello", protocol=1, capabilities=caps, **({"challenge": challenge} if challenge else {}))
    return [{"start": what}, hear("hello", protocol=1, capabilities="*", challenge=None), hello]


SEND = {"send": ["a.txt"], "delivery": "d1"}
HAVE = {"a.txt": TEXT, "big": BIG}
OFFERED = hear("offer", protocol=1, transfer_id="$t", delivery_id="d1", items=[{"id": "$i", "kind": "file", "path": "a.txt", "size": 5}])
YES = say("accept", transfer_id="$t", items=[{"id": "$i"}])
GET = {"on": "a", "receive": {"transfer_id": "$t", "item": "$i", "content": TEXT}}


def told(status, **more):
    return say("complete", transfer_id="$t", items=[{"id": "$i", "status": status, **more}])


def report(end, **more):
    return {"report": {"items": {"a.txt": end}, **more}}


initiator("a_send_that_is_confirmed", 1, "§3.2", start(**SEND), OFFERED, YES, GET, told("saved"), closed(), report("saved"), files=HAVE)
initiator(
    "a_send_that_proves_its_token", 3, "§3.4",
    start(**SEND, token="T"),
    hear("offer", protocol=1, transfer_id="$t", delivery_id="d1", auth={"$proof": {"token": "T", "operation": "offer", "challenge": C}}, items=[{"id": "$i"}]),
    YES, GET, told("saved"), report("saved"), files=HAVE, tokens=PUSH,
)
initiator(
    "a_receiver_without_tokens_gets_no_proof", 7, "§2.2",
    start(caps=["text"], challenge=None, **SEND, token="T"), hear("offer", protocol=1, transfer_id="$t", auth=None, items=[{"id": "$i"}]),
    YES, GET, told("saved"), report("saved"), files=HAVE, tokens=PUSH,
)
initiator("a_peer_without_fetch_is_not_asked", 7, "§2.2", start(caps=["token"], fetch=True, token="T"), closed(), tokens=PULL)
for name, status, more, means in [
    ("received_is_not_called_saved", "received", {}, "received"),
    ("a_skipped_item", "skipped", {}, "skipped"),
    ("a_full_disk", "failed", {"reason": "storage_full"}, "failed:storage_full"),
    ("a_file_too_large", "failed", {"reason": "too_large"}, "failed:too_large"),
    ("a_save_that_failed", "failed", {"reason": "not_saved"}, "failed:not_saved"),
    ("a_status_nobody_knows", "teleported", {}, "failed:not_saved"),
    ("a_reason_nobody_knows", "failed", {"reason": "gremlins"}, "failed:not_saved"),
]:
    initiator(name, 9, "§3.2", start(**SEND), OFFERED, YES, GET, told(status, **more), report(means), files=HAVE)
initiator("no_word_after_the_last_byte_is_unconfirmed", 9, "§3.2", start(**SEND), OFFERED, YES, GET, hang_up(), report("unconfirmed"), files=HAVE)
initiator("no_answer_to_the_offer_is_not_delivered", 9, "§3.2", start(**SEND), OFFERED, hang_up(), report("not_delivered"), files=HAVE)
initiator("a_decline", 9, "§3.2", start(**SEND), OFFERED, say("decline", transfer_id="$t", reason="user_declined"), report("not_delivered", declined="user_declined"), files=HAVE)
initiator("a_decline_nobody_knows", 9, "§3.2", start(**SEND), OFFERED, say("decline", transfer_id="$t", reason="gremlins"), report("not_delivered", declined="internal"), files=HAVE)
initiator("complete_may_answer_an_offer", 8, "§3.7", start(**SEND), OFFERED, told("saved"), report("saved"), files=HAVE)
initiator(
    "an_item_left_out_is_skipped", 7, "§3.2",
    start(send=["a.txt", "big"], delivery="d1"),
    hear("offer", transfer_id="$t", items=[{"id": "$i", "path": "a.txt"}, {"id": "$j", "path": "big"}]), YES, GET,
    say("complete", transfer_id="$t", items=[{"id": "$i", "status": "saved"}, {"id": "$j", "status": "skipped"}]),
    {"report": {"items": {"a.txt": "saved", "big": "skipped"}}}, files=HAVE,
)
BIG_OFFER = hear("offer", transfer_id="$t", items=[{"id": "$i", "path": "big", "size": 300_000}])
for name, digest, begins in [("a_sender_goes_on_from_a_good_part", {"$digest_of": BIG, "length": 200_000}, 200_000), ("a_sender_starts_over_on_a_damaged_part", "00" * 32, 0)]:
    initiator(
        name, 2, "§3.2", start(send=["big"], delivery="d1"), BIG_OFFER,
        say("accept", transfer_id="$t", items=[{"id": "$i", "offset": 200_000, "prefix_blake3": digest}]),
        {"on": "a", "receive": {"transfer_id": "$t", "item": "$i", "content": BIG, "offset": begins}},
        told("saved"), {"report": {"items": {"big": "saved"}}}, files=HAVE,
    )
for name, items in [
    ("an_accept_of_an_item_never_offered", [{"id": "nope"}]),
    ("an_accept_past_the_end", [{"id": "$i", "offset": 6, "prefix_blake3": "00" * 32}]),
    ("an_accept_with_no_digest", [{"id": "$i", "offset": 2}]),
    ("an_accept_of_nothing", []),
]:
    initiator(name, 1, "§3.1", start(**SEND), OFFERED, say("accept", transfer_id="$t", items=items), closed(), report("not_delivered"), files=HAVE)
initiator(
    "a_receiver_that_tells_its_progress", 7, "§2.2",
    start(**SEND), OFFERED, YES, say("progress", transfer_id="$t", bytes_done=1), GET, say("progress", transfer_id="$t", bytes_done=5), told("saved"), report("saved"), files=HAVE,
)
initiator(
    "a_sender_cancels", 9, "§3.2",
    start(**SEND), OFFERED, YES, GET, {"person": "cancels"}, hear("cancel", transfer_id="$t"), told("failed", reason="not_received"), report("cancelled", cancelled=True), files=HAVE,
)
initiator(
    "a_cancel_that_came_too_late", 9, "§3.2",
    start(**SEND), OFFERED, YES, GET, {"person": "cancels"}, hear("cancel", transfer_id="$t"), told("saved"), report("saved"), files=HAVE,
)
initiator(
    "a_cancel_nobody_answers", 9, "§3.2",
    start(**SEND), OFFERED, YES, GET, {"person": "cancels"}, hear("cancel", transfer_id="$t"), {"silence": 15}, report("unconfirmed", cancelled=True), files=HAVE,
)
initiator("a_cancel_before_the_answer_is_at_once", 9, "§3.2", start(**SEND), OFFERED, {"person": "cancels"}, hear("cancel", transfer_id="$t"), report("cancelled", cancelled=True), files=HAVE)
GIVE = say("offer", protocol=1, transfer_id="t1", delivery_id="d1", items=[A])
ASKED = hear("fetch", protocol=1, delivery_id=None, auth={"$proof": {"token": "T", "operation": "fetch", "challenge": C}})
initiator(
    "a_fetch", 1, "§3.2",
    start(fetch=True, token="T"), ASKED, GIVE, accept("1"), stream("1"), complete(_1="saved"), hang_up(), IN_A, report("saved"), tokens=PULL,
)
initiator(
    "a_fetch_that_had_everything_says_so", 8, "§3.7",
    start(fetch=True, token="T"), ASKED, GIVE, accept("1"), stream("1"), IN_A, hang_up(), {"report": {}},
    start(fetch=True, token="T", delivery="d1"), hear("fetch", delivery_id="d1", auth="*"),
    say("offer", protocol=1, transfer_id="t2", delivery_id="d1", items=[A]), complete(t="t2", _1="saved"), hang_up(), IN_A, report("saved"), tokens=PULL,
)
initiator(
    "a_fetch_that_gets_another_delivery_takes_nothing", 8, "§3.7",
    start(fetch=True, token="T", delivery="d1"), hear("fetch", delivery_id="d1"),
    say("offer", protocol=1, transfer_id="t2", delivery_id="d2", items=[A]), {"on": "a", "refused": True}, {"files": {}}, tokens=PULL,
)


def write(name, scenarios, about):
    names = [s["name"] for s in scenarios]
    assert len(set(names)) == len(names)
    lines = []
    for s in scenarios:
        head = json.dumps({k: v for k, v in s.items() if k != "steps"}, ensure_ascii=False)[1:-1]
        steps = ",\n   ".join(json.dumps(step, ensure_ascii=False) for step in s["steps"])
        lines.append(f"  {{{head}, \"steps\": [\n   {steps}]}}")
    text = '{"about": ' + json.dumps(about) + ', "scenarios": [\n' + ",\n".join(lines) + "\n]}\n"
    (FOLDER / name).write_text(text, encoding="utf-8", newline="\n")
    print(len(scenarios), "scenarios")


if __name__ == "__main__":
    write("scenarios.json", scenarios, "Conversations with a PeerDrop peer. docs/protocol/conformance.md explains the steps. Made by scenarios.py.")
