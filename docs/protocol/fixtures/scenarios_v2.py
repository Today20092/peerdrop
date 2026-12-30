# /// script
# requires-python = ">=3.11"
# ///
"""Writes scenarios-v2.json: conversations over /peerdrop/2 that a peer must hold its side of.

    uv run docs/protocol/fixtures/scenarios_v2.py

docs/protocol/conformance.md says what each step means. Scenarios whose name starts with
`stream_` or `header_` are the cases of data-v2.json, sent to a live receiver.
"""

import json
import re
import struct

from scenarios import (
    BIG,
    FOLDER,
    NOT_RECEIVED,
    TEXT,
    closed,
    complete,
    connect,
    decline,
    end,
    file,
    files,
    hang_up,
    hear,
    say,
    stream,
    write,
)

LIMITS = {
    "max_control_bytes": 65_536,
    "max_list_bytes": 2_097_152,
    "max_items_per_page": 10_000,
    "max_total_items": 10_000,
    "max_concurrent_streams": 4,
    "max_path_bytes": 1024,
}
# `null`: the field is absent.
NO_LABELS = dict.fromkeys(("app", "app_version", "device_name", "device_kind"))
# Without `multi_transfer`: these are sessions with one transfer, on control stream 0.
RICH = ["pause", "bao_ranges", "paged_manifest", "token", "fetch", "delivery", "x-preview", "later"]
PROOF = {"token_id": "0011223344556677", "mac": "ab" * 32}
EMPTY = {"text": ""}
A = file("1", "a.txt")
B = file("2", "b.txt")
IN_A = {"files": {"a.txt": TEXT}}
NOTHING = {"files": {}}
BROKEN = closed(code=1)
DONE = closed(code=0)

scenarios = []


def flat(steps):
    return [s for step in steps for s in (flat(step) if isinstance(step, list) else [step])]


def scenario(name, role, rule, steps, **setup):
    scenarios.append({"name": name, "role": role, "rule": rule, "setup": setup, "steps": flat(steps)})


def acceptor(name, rule, *steps, **setup):
    scenario(name, "acceptor", rule, steps, **setup)


def initiator(name, rule, *steps, **setup):
    scenario(name, "initiator", rule, steps, files={"a.txt": TEXT, "big": BIG, "empty": EMPTY}, **setup)


def prove(t="t1", **wrong):
    """The `auth` of an offer with this id, or as wrong as `wrong` says."""
    return {"$prove": {"token": "token", "operation": "offer", "transfer_id": t} | wrong}


def pushes(**limits):
    """Setup: strangers are refused, and `token` opens the folder `in`."""
    return {"unknown_peers": "refuse", "tokens": {"token": {"grant": "push", "target": "in"} | limits}}


# --- The script connects


def hello(caps=(), limits=None, policy="auto", on="a", **more):
    """As a richer peer, which needs a challenge and one more limit, when `caps` says so."""
    more |= {"challenge": "5f" * 32} if "token" in caps else {}
    limits = LIMITS | ({"max_concurrent_transfers": 4} if "multi_transfer" in caps else {}) | (limits or {})
    return say("hello", on, **({"protocol": 2} | more), capabilities=list(caps), limits=limits, route_policy=policy)


def greeted(on="a"):
    # An acceptor keeps its labels to itself (§4.1).
    return hear("hello", on, protocol=2, capabilities="*", limits="*", route_policy="auto", **NO_LABELS)


def meet(on="a", **kw):
    return [connect(on), hello(on=on, **kw), greeted(on)]


def offer(*items, t="t1", on="a", **more):
    return say("offer", on, transfer_id=t, items=list(items), **more)


def accept(*ids, t="t1", on="a"):
    return hear("accept", on, transfer_id=t, items=[{"id": i, "offset": None} for i in ids])


def rest(id, content, length, t="t2", on="a2"):
    """The receiver asks for what follows the first `length` bytes."""
    return hear("accept", on, transfer_id=t, items=[{"id": id, "offset": length, "prefix_blake3": {"$digest_of": content, "length": length}}])


def cancel(t="t1", reason="user_cancelled", **more):
    return say("cancel", transfer_id=t, reason=reason, **more)


def stopped(code=0):
    """The receiver asked the script to stop the last stream it left open."""
    return {"on": "a", "stopped": code}


def raw(hex):
    """Bytes on the control stream, as they are."""
    return {"on": "a", "raw": hex}


acceptor("a_file_arrives", "§1.1", meet(), offer(A), accept("1"), stream("1"), complete(_1="saved"), hang_up(), IN_A)
acceptor("a_richer_peer_sends_to_a_minimal_one", "§4.3", meet(caps=RICH, app="script", device_name="script", device_kind="fridge"), offer(A), accept("1"), stream("1"), complete(_1="saved"), IN_A)
acceptor("empty_files_and_folders_arrive", "§7.2", meet(), offer(file("1", "in/empty", 0), {"id": "2", "kind": "dir", "path": "in/none"}), accept("1", "2"), stream("1", EMPTY), complete(_1="saved", _2="saved"), files(in__empty=EMPTY))
acceptor("a_length_nobody_knows", "§7.2", meet(), offer({"id": "1", "kind": "file", "path": "pipe", "seekable": False}), accept("1"), stream("1", BIG, body_len="unknown"), complete(_1="saved"), files(pipe=BIG))
acceptor("only_some_items_are_taken", "§6.4", meet(), offer(A, B), accept("2"), stream("2"), complete(_1="skipped", _2="saved"), files(**{"b.txt": TEXT}), takes=["b.txt"])
acceptor("a_bad_path_loses_only_that_item", "§6.3", meet(), offer(A, file("2", "../b.txt")), accept("1"), stream("1"), complete(_1="saved", _2="skipped"), IN_A)
acceptor("a_kind_nobody_knows_is_left_out", "§6.1", meet(), offer(A, {"id": "2", "kind": "text", "path": "b", "text": "hi"}), accept("1"), stream("1"), complete(_1="saved", _2="skipped"), IN_A)
acceptor("after_a_no_the_sender_may_offer_again", "§4.2", meet(), offer(A), decline("user_declined", transfer_id="t1"), cancel(), offer(B, t="t2"), decline("user_declined", transfer_id="t2"), {"asked": 2}, NOTHING, person="no")
acceptor("nothing_in_it_can_be_taken", "§6.4", meet(), offer(file("1", "../a")), decline("unsupported", transfer_id="t1"), {"asked": 0})
acceptor("strangers_are_refused", "§9.1", meet(), offer(A), decline("unauthorized", transfer_id="t1"), NOTHING, unknown_peers="refuse")
acceptor("two_items_at_one_path", "§6.3", meet(), offer(A, file("2", "a.txt")), decline("manifest_invalid", transfer_id="t1"), {"asked": 0})
acceptor("a_file_that_is_also_a_folder", "§6.3", meet(), offer(A, file("2", "a.txt/b")), decline("manifest_invalid", transfer_id="t1"), {"asked": 0})
TWICE = [A, file("2", "a.txt")]
acceptor("the_first_reason_is_the_answer", "§6.4", meet(caps=["token"], limits={"max_file_bytes": 4}), offer(*TWICE, auth=PROOF), decline("token_invalid", transfer_id="t1"), offer(*TWICE, t="t2"), decline("manifest_invalid", transfer_id="t2"), {"asked": 0})
acceptor("a_proof_is_never_ignored", "§4.3", meet(caps=["token"]), offer(A, auth=PROOF), decline("token_invalid", transfer_id="t1"), {"asked": 0}, NOTHING)
acceptor("a_file_over_the_senders_own_cap", "§4.5", meet(limits={"max_file_bytes": 4}), offer(A), decline("too_large", transfer_id="t1"), {"asked": 0})
acceptor("more_items_than_the_limit", "§4.5", meet(limits={"max_items_per_page": 1}), offer(A, B), BROKEN, {"asked": 0})
acceptor("the_total_binds_only_with_pages", "§4.5", meet(limits={"max_total_items": 1}), offer(A, B), accept("1", "2"), stream("1"), stream("2"), complete(_1="saved", _2="saved"), files(**{"a.txt": TEXT, "b.txt": TEXT}))
acceptor("a_transfer_id_used_twice", "§4.2", meet(), offer(A), decline("user_declined"), offer(A), BROKEN, {"asked": 1}, person="no")
acceptor("a_sender_that_allows_only_private_relays", "§5.2", meet(policy="private_only"), offer(A), accept("1"), stream("1"), complete(_1="saved"), IN_A)
acceptor("a_sender_that_stays_on_the_local_network", "§5.2", meet(policy="local_only"), offer(A), accept("1"), stream("1"), complete(_1="saved"), IN_A)
acceptor("a_sender_that_wants_no_relayed_bytes", "§5.2", meet(policy="direct_only"), offer(A), accept("1"), stream("1"), complete(_1="saved"), IN_A)
acceptor("a_probe_shows_nothing_to_strangers", "§10.2", connect(), say("probe"), hear("refused", reason="not_discoverable"), unknown_peers="refuse")
acceptor("a_visible_peer_answers_a_probe", "§10.2", connect(), say("probe"), hear("profile", protocol=2, app="*", device_name="*", capabilities="*"))
acceptor("a_probe_after_the_hello", "§10.2", meet(), say("probe"), BROKEN)
acceptor("a_hello_after_the_probe", "§10.2", connect(), say("probe"), hear("profile"), hello(), {"on": "a", "closed": True})

# Malformed: no answer, and the connection closes with code 1.
acceptor("the_v1_protocol_number", "§4.1", connect(), hello(protocol=1), BROKEN)
acceptor("an_offer_before_the_hello", "§4.1", connect(), offer(A), BROKEN, {"asked": 0})
acceptor("a_second_hello", "§4.1", meet(), hello(), BROKEN)
acceptor("a_hello_too_long", "§3.1", connect(), raw("00001001"), BROKEN)
acceptor("an_offer_too_long", "§3.1", meet(), raw("00200001"), BROKEN)
acceptor("a_list_where_none_may_come", "§3.1", meet(), offer(A), {"asked": 1}, raw("00010001"), BROKEN, NOTHING, person="waits")
acceptor("not_json", "§3.3", meet(), raw("000000027b7b"), BROKEN)
acceptor("a_fetch_from_a_peer_that_shares_nothing", "§4.3", meet(caps=RICH), say("fetch", transfer_id="t1"), decline("unauthorized", transfer_id="t1"))
acceptor("a_fetch_nobody_agreed_on", "§4.3", meet(), say("fetch", transfer_id="t1"), BROKEN)
acceptor("a_page_nobody_agreed_on", "§4.3", meet(), offer(A, page_index=1, first_item=2), BROKEN, {"asked": 0})
acceptor("a_cancel_of_one_item_nobody_agreed_on", "§4.3", meet(), offer(A, B), accept("1", "2"), cancel(item_ids=["1"]), BROKEN, NOTHING)
acceptor("another_transfer_is_cancelled", "§6.2", meet(), offer(A), accept("1"), cancel("t9"), BROKEN, NOTHING)
acceptor("a_second_control_stream", "§4.2", meet(), offer(A), accept("1"), {"on": "a", "second": 1}, stream("1"), complete(_1="saved"), IN_A)

# Data streams.
acceptor(
    "streams_that_fit_nothing_are_stopped", "§7.1",
    meet(), offer(A), accept("1"),
    stream("9", end="open"), stopped(), stream("1", t="t9", end="open"), stopped(), stream("1", mode=1, body_len=5, end="open"), stopped(),
    stream("1"), complete(_1="saved"), IN_A,
)  # fmt: skip
acceptor("a_second_stream_for_one_file", "§7.1", meet(), offer(A, B), accept("1", "2"), stream("1"), {"has_file": {"a.txt": TEXT}}, stream("1", end="open"), stopped(), stream("2"), complete(_1="saved", _2="saved"))
acceptor("a_sender_that_cannot_go_on", "§7.6", meet(), offer(A, file("2", "big", 300_000)), accept("1", "2"), stream("2", BIG, send=200_000), stream("1"), complete(_1="saved", _2=NOT_RECEIVED), IN_A)
acceptor("a_file_that_never_comes", "§3.4", meet(), offer(A, B), accept("1", "2"), stream("1"), {"silence": 60}, complete(_1="saved", _2=NOT_RECEIVED), IN_A)
acceptor("a_session_where_nothing_starts", "§3.4", meet("b"), meet(), offer(A), decline("user_declined", transfer_id="t1"), {"silence": 30}, {"on": "b", "closed": 0}, DONE, person="no")

# Cancel (§6.7).
acceptor("a_cancel_before_the_answer_is_not_answered", "§6.7", meet(), offer(A), {"asked": 1}, say("progress", transfer_id="t1", phase="waiting_consent"), cancel(), {"on": "a", "closed": True}, NOTHING, person="waits")
acceptor("a_sender_cancels", "§6.7", meet(), offer(A, file("2", "big", 300_000)), accept("1", "2"), stream("1"), {"has_file": {"a.txt": TEXT}}, stream("2", BIG, send=200_000, end="open"), {"unfinished": 1}, cancel(), complete(_1="saved", _2="cancelled"), IN_A, {"unfinished": 0})
acceptor("a_receiver_cancels", "§6.7", meet(), offer(file("1", "big", 300_000)), accept("1"), stream("1", BIG, send=200_000, end="open"), {"unfinished": 1}, {"person": "cancels"}, hear("cancel", transfer_id="t1", reason="user_cancelled", item_ids=None), complete(_1="cancelled"), NOTHING, {"unfinished": 0})
acceptor("a_cancel_after_the_results", "§6.7", meet(), offer(A), accept("1"), stream("1"), complete(_1="saved"), cancel(), hang_up(), IN_A)

# Going on after a cut (§7.2), and what is remembered of a delivery (§9.4).
D = {"delivery_id": "d1"}
CUT_FILE = file("1", "big", 300_000)
CUT = [*meet(), offer(CUT_FILE, **D), accept("1"), stream("1", BIG, send=250_000, end="open"), {"unfinished": 1}, hang_up()]
IN_BIG = files(big=BIG)
acceptor("a_cut_file_goes_on_where_it_stopped", "§7.2", CUT, {"restart": True}, meet("a2"), offer(CUT_FILE, t="t2", on="a2", **D), rest("1", BIG, "$offset"), stream("1", BIG, t="t2", on="a2", offset="$offset"), complete(t="t2", on="a2", _1="saved"), IN_BIG, {"unfinished": 0})
acceptor("a_sender_may_start_over_instead_of_going_on", "§7.2", CUT, meet("a2"), offer(CUT_FILE, t="t2", on="a2", **D), rest("1", BIG, "$offset"), stream("1", BIG, t="t2", on="a2"), complete(t="t2", on="a2", _1="saved"), IN_BIG, {"unfinished": 0})
acceptor("another_peer_never_hears_of_a_part", "§7.2", CUT, meet("b"), offer(CUT_FILE, t="t2", on="b", **D), accept("1", t="t2", on="b"))
acceptor("a_part_of_another_delivery_is_not_used", "§7.2", CUT, meet("a2"), offer(CUT_FILE, t="t2", on="a2", delivery_id="d2"), accept("1", t="t2", on="a2"))
acceptor("a_part_of_a_forgotten_delivery_is_not_used", "§7.2", CUT, {"restart": True}, {"forget": True}, meet("a2"), offer(CUT_FILE, t="t2", on="a2", **D), accept("1", t="t2", on="a2"), stream("1", BIG, t="t2", on="a2"), complete(t="t2", on="a2", _1="saved"), IN_BIG)

SAVED = [*meet(), offer(A, **D), accept("1"), stream("1"), complete(_1="saved"), hang_up(), {"restart": True}]
WHOLE = {"$digest_of": TEXT, "length": 5}
PROVE = rest("1", TEXT, 5)
acceptor("a_saved_file_with_its_digest_is_known", "§9.4", SAVED, meet("a2"), offer(file("1", "a.txt", blake3=WHOLE), t="t2", on="a2", **D), complete(t="t2", on="a2", _1="saved"), IN_A, {"file_count": 1})
acceptor("a_saved_file_is_proved_without_its_bytes", "§9.4", SAVED, meet("a2"), offer(A, t="t2", on="a2", **D), PROVE, stream("1", t="t2", on="a2", offset=5), complete(t="t2", on="a2", _1="saved"), {"file_count": 1}, IN_A)
acceptor("a_saved_file_is_proved_by_sending_it_all", "§9.4", SAVED, meet("a2"), offer(A, t="t2", on="a2", **D), PROVE, stream("1", t="t2", on="a2"), complete(t="t2", on="a2", _1="saved"), {"file_count": 1}, IN_A)
acceptor("an_edited_file_never_gets_the_old_receipt", "§9.4", SAVED, meet("a2"), offer(A, t="t2", on="a2", **D), PROVE, stream("1", {"text": "hellO"}, t="t2", on="a2"), complete(t="t2", on="a2", _1=end("failed", "hash_mismatch")), {"file_count": 1}, IN_A)
acceptor("a_changed_item_is_another_delivery", "§9.4", SAVED, meet("a2"), offer(file("1", "a.txt", 6), t="t2", on="a2", **D), decline("delivery_conflict", "a2", transfer_id="t2"), offer(file("1", "a.txt", modified_ms=1), t="t3", on="a2", **D), decline("delivery_conflict", "a2"), offer(file("1", "a.txt", blake3="00" * 32), t="t4", on="a2", **D), decline("delivery_conflict", "a2"), offer(A, B, t="t5", on="a2", **D), decline("delivery_conflict", "a2"), IN_A)
PIPE = {"id": "1", "kind": "file", "path": "a.txt", "seekable": False}
acceptor("a_saved_pipe_cannot_be_proved", "§9.4", meet(), offer(PIPE, **D), accept("1"), stream("1", body_len="unknown"), complete(_1="saved"), hang_up(), meet("a2"), offer(PIPE, t="t2", on="a2", **D), decline("delivery_conflict", "a2", transfer_id="t2"), IN_A)
acceptor("only_the_lost_item_is_sent_again", "§9.4", meet(), offer(A, B, **D), accept("1", "2"), stream("1"), stream("2", send=2), complete(_1="saved", _2=NOT_RECEIVED), hang_up(), meet("a2"), offer(file("1", "a.txt", blake3=WHOLE), B, t="t2", on="a2", **D), hear("accept", "a2", transfer_id="t2", items=[{"id": "2"}]), stream("2", t="t2", on="a2"), complete(t="t2", on="a2", _1="saved", _2="saved"), files(**{"a.txt": TEXT, "b.txt": TEXT}), {"file_count": 2})

DATA = json.loads((FOLDER / "data-v2.json").read_text("utf-8"))


def slug(name):
    return re.sub(r"[^a-z0-9]+", "_", name.lower()).strip("_")


for case in DATA["cases"]:
    if case["accepted_offset"]:
        continue  # only for a receiver that asks for the rest of a file
    known = {"size": case["offered_size"], "blake3": case["offered_blake3"]}
    item = {"id": DATA["item_id"], "kind": "file", "path": "f", **{k: v for k, v in known.items() if v is not None}}
    result = "saved" if case["result"] == "saved" else end("failed", case["result"])
    # What did arrive of a file whose size is known may wait for the next attempt.
    may_stay = case["result"] == "not_received" and case["offered_size"] is not None
    kept = {"f": {"hex": case["whole_hex"]}} if result == "saved" else {}
    acceptor(f"stream_{slug(case['name'])}", "§7.3", meet(), offer(item, t=DATA["transfer_id"]), accept(item["id"], t=DATA["transfer_id"]), {"on": "a", "stream": {"hex": case["stream_hex"]}}, complete(t=DATA["transfer_id"], _1=result), {"files": kept}, *([] if may_stay else [{"unfinished": 0}]))  # fmt: skip
for case in DATA["bad_headers"]:
    acceptor(f"header_{slug(case['name'])}", "§7.1", meet(), offer(A, t=DATA["transfer_id"]), accept("1", t=DATA["transfer_id"]), {"on": "a", "stream": {"hex": case["stream_hex"]}}, BROKEN, NOTHING)  # fmt: skip

# --- The implementation connects


def start(answer=None, **what):
    """The implementation connects and greets; the script answers."""
    what = {"send": ["a.txt"]} | what
    return [{"start": what}, hear("hello", protocol=2, capabilities="*", limits="*", route_policy="auto"), answer or hello()]


def offered(path="a.txt", size=5, auth=None):
    return hear("offer", transfer_id="$t", auth=auth, manifest=None, items=[{"id": "$i", "kind": "file", "path": path, "size": size}])


def yes(*items):
    return say("accept", transfer_id="$t", items=list(items) or [{"id": "$i"}])


def get(content=TEXT, item="$i", **more):
    return {"on": "a", "receive": {"transfer_id": "$t", "item": item, "content": content, **more}}


def told(status, **more):
    return say("complete", transfer_id="$t", items=[{"id": "$i", "status": status, **more}])


def report(end, path="a.txt", **more):
    return {"report": {"items": {path: end}, **more}}


NO = report("not_delivered")

initiator("a_file_is_sent", "§1.1", start(), offered(), yes(), get(), told("saved"), DONE, report("saved"))
initiator("a_minimal_peer_sends_to_a_richer_one", "§4.3", start(hello(RICH, app="script")), offered(), yes(), get(), told("saved"), DONE, report("saved"))
initiator("an_empty_file_is_sent", "§7.2", start(send=["empty"]), offered("empty", 0), yes(), get(EMPTY), told("saved"), DONE, report("saved", "empty"))
initiator("a_pipe_is_sent", "§7.2", start(send=[], pipe={"pipe": BIG}), offered("pipe", None), yes(), get(BIG, body_len="unknown"), told("saved"), DONE, report("saved", "pipe"))
initiator("a_token_is_not_dropped_for_a_minimal_peer", "§4.4", start(token=True), DONE, NO)
initiator("a_token_is_not_dropped_for_a_richer_peer", "§4.4", start(hello(RICH), token="token"), offered(auth={"$proof": {"token": "token", "operation": "offer", "transfer_id": "$t", "challenge": "5f" * 32}}), yes(), get(), told("saved"), DONE, report("saved"), tokens={"token": {"grant": "push", "target": "in"}})
initiator("a_meeting_shows_no_labels", "§4.1", {"start": {"send": ["a.txt"], "labels": False}}, hear("hello", protocol=2, capabilities="*", limits="*", route_policy="auto", **NO_LABELS), say("decline", reason="unauthorized"), DONE, report("not_delivered", declined="unauthorized"))
initiator("a_receiver_that_stays_on_the_local_network", "§5.2", start(hello(policy="local_only")), offered(), yes(), get(), told("saved"), DONE, report("saved"))
initiator("a_receiver_that_wants_no_relayed_bytes", "§5.2", start(hello(policy="direct_only")), offered(), yes(), get(), told("saved"), DONE, report("saved"))
initiator("a_receiver_may_ask_for_the_rest", "§7.2", start(), offered(), yes({"id": "$i", "offset": 3, "prefix_blake3": {"$digest_of": TEXT, "length": 3}}), get(offset=3, or_whole=True), told("saved"), DONE, report("saved"))
initiator("a_receiver_may_ask_only_for_the_digest", "§9.4", start(), offered(), yes({"id": "$i", "offset": 5, "prefix_blake3": {"$digest_of": TEXT, "length": 5}}), get(offset=5, or_whole=True), told("saved"), DONE, report("saved"))
initiator("a_receiver_whose_part_is_damaged", "§7.2", start(), offered(), yes({"id": "$i", "offset": 3, "prefix_blake3": "00" * 32}), get(), told("saved"), DONE, report("saved"))
initiator("a_receiver_leaves_one_out", "§6.4", start(send=["a.txt", "big"]), hear("offer", transfer_id="$t", items=[{"id": "$i", "path": "a.txt"}, {"id": "$j", "path": "big"}]), yes(), get(), say("complete", transfer_id="$t", items=[{"id": "$i", "status": "saved"}, {"id": "$j", "status": "skipped"}]), DONE, {"report": {"items": {"a.txt": "saved", "big": "skipped"}}})  # fmt: skip
initiator("progress_is_only_advice", "§6.6", start(), offered(), say("progress", transfer_id="$t", phase="waiting_consent"), yes(), say("progress", transfer_id="$t", items=[{"id": "$i", "phase": "committing", "bytes_done": 5}]), get(), told("saved"), DONE, report("saved"))
initiator("complete_may_answer_an_offer", "§9.4", start(), offered(), told("saved"), DONE, report("saved"))
for name, status, more, means in [
    ("received_is_not_called_saved", "received", {}, "received"),
    ("a_full_disk", "failed", {"reason": "storage_full"}, "failed:storage_full"),
    ("a_status_nobody_knows", "teleported", {}, "failed:not_saved"),
    ("a_reason_nobody_knows", "failed", {"reason": "gremlins"}, "failed:not_saved"),
]:
    initiator(name, "§6.8", start(), offered(), yes(), get(), told(status, **more), DONE, report(means))
initiator("a_receiver_stops_a_stream", "§7.6", start(send=["big"]), offered("big", 300_000), yes(), {"on": "a", "stop": 0}, told("failed", reason="storage_full"), DONE, report("failed:storage_full", "big"))
initiator("a_file_that_changed_is_cut_short", "§7.6", start(), offered(), {"change": {"a.txt": {"text": "hello again"}}}, yes(), get(short=True), told("failed", reason="not_received"), DONE, report("failed:not_received"))
initiator("no_word_after_the_last_byte", "§6.8", start(), offered(), yes(), get(), hang_up(), report("unconfirmed"))
initiator("no_answer_to_the_offer", "§6.8", start(), offered(), hang_up(), NO)
for reason, means in [("user_declined", "user_declined"), ("no_answer", "no_answer"), ("manifest_invalid", "manifest_invalid"), ("gremlins", "internal")]:
    initiator(f"a_decline_{reason}", "§6.4", start(), offered(), say("decline", transfer_id="$t", reason=reason), DONE, report("not_delivered", declined=means))
initiator("a_declined_hello", "§4.1", start(say("decline", reason="busy")), DONE, report("not_delivered", declined="busy"))
initiator("a_receiver_that_allows_only_private_relays", "§5.2", start(hello(policy="private_only")), offered(), yes(), get(), told("saved"), DONE, report("saved"))
initiator("a_file_over_the_receivers_cap", "§4.5", start(hello(limits={"max_file_bytes": 4})), DONE, report("not_delivered", declined="too_large"))
initiator("more_files_than_the_receiver_lists", "§4.5", start(hello(limits={"max_items_per_page": 1}), send=["a.txt", "big"]), DONE, {"report": {"items": {"a.txt": "not_delivered", "big": "not_delivered"}}})
initiator("more_files_than_the_receivers_total", "§4.5", start(hello(caps=["paged_manifest"], limits={"max_total_items": 1}), send=["a.txt", "big"]), DONE, {"report": {"items": {"a.txt": "not_delivered", "big": "not_delivered"}}})

# Malformed.
initiator("an_acceptor_with_the_v1_number", "§4.1", start(hello(protocol=1)), BROKEN, NO)
initiator("an_acceptor_without_limits", "§4.5", start(say("hello", protocol=2, capabilities=[], route_policy="auto")), BROKEN, NO)
initiator("a_greeting_too_long", "§3.1", start(raw("00001001")), BROKEN, NO)
initiator("an_answer_too_long", "§3.1", start(), offered(), raw("00200001"), BROKEN, NO)
for name, items in [
    ("an_accept_of_nothing", []),
    ("an_accept_of_an_item_never_offered", [{"id": "nope"}]),
    ("an_accept_given_twice", [{"id": "$i"}, {"id": "$i"}]),
    ("an_accept_past_the_end", [{"id": "$i", "offset": 6, "prefix_blake3": "00" * 32}]),
    ("an_accept_with_no_digest", [{"id": "$i", "offset": 2}]),
    ("an_accept_of_ranges_nobody_agreed_on", [{"id": "$i", "ranges": [[0, 1]]}]),
]:
    initiator(name, "§6.4", start(hello(RICH)), offered(), say("accept", transfer_id="$t", items=items), BROKEN, NO)
initiator("a_result_for_another_item", "§6.8", start(), offered(), yes(), get(), say("complete", transfer_id="$t", items=[{"id": "nope", "status": "saved"}]), BROKEN, report("unconfirmed"))

# Cancel (§6.7).
STOP = [{"person": "cancels"}, hear("cancel", transfer_id="$t", reason="user_cancelled", item_ids=None)]
initiator("a_cancel_of_an_open_offer_is_at_once", "§6.7", start(), offered(), STOP, report("cancelled", cancelled=True))
initiator("a_cancel_that_crosses_the_accept", "§6.7", start(), offered(), STOP, yes(), told("cancelled"), DONE, report("cancelled", cancelled=True))
initiator("a_cancel_that_came_too_late", "§6.7", start(), offered(), yes(), get(), STOP, told("saved"), DONE, report("saved", cancelled=True))
initiator("a_cancel_nobody_answers", "§6.7", start(), offered(), yes(), get(), STOP, {"silence": 15}, DONE, report("unconfirmed", cancelled=True))
initiator("the_receiver_cancels", "§6.7", start(), offered(), yes(), get(), say("cancel", transfer_id="$t", reason="later"), told("cancelled"), DONE, report("cancelled", cancelled=True))

# Ranges (§7.4, §7.5). `BIG` has 19 chunk groups, and 300,000 bytes.
BAO = ["bao_ranges"]
BIG_ITEM = file("1", "big", 300_000, blake3={"$digest_of": BIG, "length": 300_000})


def ranged(t="t1", on="a", item=BIG_ITEM):
    return [*meet(on, caps=BAO), offer(item, t=t, on=on, **D), hear("accept", on, transfer_id=t, items=[{"id": "1", "offset": None, "prefix_blake3": None, "ranges": "*"}])]


def send_ranges(content=BIG, t="t1", on="a", **change):
    return {"on": on, "send_ranges": {"transfer_id": t, "item": "1", "content": content, **({"change": change} if change else {})}}


LOST, DIFFERS = end("failed", "not_received"), end("failed", "hash_mismatch")
acceptor("a_file_comes_in_ranges", "§7.4", ranged(), send_ranges(), complete(_1="saved"), IN_BIG, {"unfinished": 0})
for name, change, means in [
    ("that_differs", {"flip": True}, DIFFERS),
    ("cut_short", {"cut": 1}, LOST),
    ("with_bytes_after_it", {"add_hex": "00"}, LOST),
]:
    acceptor(f"a_range_{name}_is_asked_for_again", "§7.5", ranged(), send_ranges(group=18, times=1, **change), complete(_1="saved"), IN_BIG)
    acceptor(f"a_range_{name}_twice_ends_the_file", "§7.5", ranged(), send_ranges(group=18, times=2, **change), complete(_1=means), NOTHING)
acceptor("ranges_of_another_file", "§7.5", ranged(item=file("1", "big", 300_000, blake3="00" * 32)), send_ranges(), complete(_1=DIFFERS), NOTHING)
acceptor("a_size_that_is_not_the_files", "§7.5", ranged(item=BIG_ITEM | {"size": 299_999}), send_ranges({"pattern": 299_999}), complete(_1=DIFFERS), NOTHING)
acceptor("what_came_in_ranges_stays_for_the_next_attempt", "§7.4", ranged(), send_ranges(group=18, times=2, flip=True), complete(_1=DIFFERS), hang_up(), {"restart": True}, ranged("t2", "a2"), send_ranges(t="t2", on="a2"), complete(t="t2", on="a2", _1="saved"), IN_BIG, {"unfinished": 0})
acceptor(
    "streams_that_are_no_open_range_are_stopped", "§7.4", ranged(),
    # Inside a group, up to inside a group, past the end, and the whole file.
    stream("1", BIG, mode=1, body_len=16_383, send=0, end="open"), stopped(),
    stream("1", BIG, mode=1, body_len=16_385, send=0, end="open"), stopped(),
    stream("1", BIG, mode=1, body_len=311_296, send=0, end="open"), stopped(),
    stream("1", BIG, end="open"), stopped(),
    send_ranges(), complete(_1="saved"), IN_BIG,
)  # fmt: skip


def offer_ranges(caps=BAO):
    return [*start(hello(caps), send=["big"], digests=True), hear("offer", transfer_id="$t", items=[{"id": "$i", "path": "big", "size": 300_000, "blake3": {"$digest_of": BIG, "length": 300_000}}])]


def more(*ranges, **other):
    return say("range_request", **({"transfer_id": "$t", "item_id": "$i", "ranges": list(ranges)} | other))


LAST = yes({"id": "$i", "ranges": [[18, 19]]})
initiator("a_file_is_sent_in_ranges", "§7.4", offer_ranges(), LAST, get(BIG, range=[18, 19]), more([0, 11]), get(BIG, range=[0, 11]), more([11, 18]), get(BIG, range=[11, 18]), told("saved"), DONE, report("saved", "big"))
initiator("one_group_is_sent_again", "§7.4", offer_ranges(), yes({"id": "$i", "ranges": [[7, 8]]}), get(BIG, range=[7, 8]), more([7, 8]), get(BIG, range=[7, 8]), told("saved"), DONE, report("saved", "big"))
initiator("a_file_with_a_digest_may_go_whole", "§7.4", offer_ranges(), yes(), get(BIG), told("saved"), DONE, report("saved", "big"))
initiator("a_file_that_changed_is_not_sent_in_ranges", "§7.6", offer_ranges(), {"change": {"big": {"pattern": 300_001}}}, LAST, get(BIG, short=True, range=[18, 19]), told("failed", reason="not_received"), DONE, report("failed:not_received", "big"))
BIG_NO = report("not_delivered", "big")
for name, ranges in [
    ("past_the_end", [[18, 20]]),
    ("of_nothing", [[3, 3]]),
    ("over_each_other", [[0, 2], [1, 3]]),
    ("out_of_order", [[2, 3], [0, 1]]),
]:
    initiator(f"an_accept_of_ranges_{name}", "§7.4", offer_ranges(), yes({"id": "$i", "ranges": ranges}), BROKEN, BIG_NO)
for name, request in [
    ("past_the_end", more([18, 20])),
    ("over_each_other", more([0, 2], [1, 3])),
    ("for_an_item_never_offered", more([0, 1], item_id="nope")),
    ("for_another_transfer", more([0, 1], transfer_id="t9")),
]:
    # Only the last group left the sender before the interruption (§6.8).
    initiator(f"a_range_request_{name}", "§7.4", offer_ranges(), LAST, get(BIG, range=[18, 19]), request, BROKEN, BIG_NO)
initiator("a_range_request_for_a_file_that_goes_whole", "§7.4", offer_ranges(), yes(), get(BIG), more([0, 1]), BROKEN, report("unconfirmed", "big"))
initiator("a_range_request_nobody_agreed_on", "§4.3", start(hello(["x-preview"])), offered(), yes(), get(), more([0, 1]), BROKEN, report("unconfirmed"))
initiator("a_range_request_before_the_answer", "§7.4", offer_ranges(), more([0, 1]), BROKEN, BIG_NO)
# What a sender claims of a file in ranges that has no result (§6.8): each group has to go out, in
# whatever order. A range that failed leaves its hole, though one before it went out; and a retry of
# the same delivery sends only what is missing.
SENT_LAST, GROWN = [LAST, get(BIG, range=[18, 19])], {"change": {"big": {"pattern": 300_001}}}
initiator("a_range_file_that_went_out_in_another_order", "§6.8", offer_ranges(), SENT_LAST, more([0, 11]), get(BIG, range=[0, 11]), more([11, 18]), get(BIG, range=[11, 18]), hang_up(), report("unconfirmed", "big"))
initiator(
    "a_range_file_with_a_range_that_failed", "§6.8", offer_ranges(), SENT_LAST, GROWN, more([0, 11]), get(BIG, short=True, range=[0, 11]),
    more([11, 18]), get(BIG, short=True, range=[11, 18]), hang_up(), BIG_NO,
)  # fmt: skip
AGAIN_IN_RANGES = [*start(hello(BAO), send=["big"], digests=True, delivery="d1"), *offer_ranges()[3:]]
initiator(
    "a_range_file_goes_on_in_a_retry", "§6.8", AGAIN_IN_RANGES, SENT_LAST, more([0, 11]), get(BIG, range=[0, 11]), hang_up(), BIG_NO,
    *(json.loads(json.dumps(step).replace("$t", "$u")) for step in [
        *AGAIN_IN_RANGES, yes({"id": "$i", "ranges": [[11, 18]]}), get(BIG, range=[11, 18]), told("saved"), DONE, report("saved", "big"),
    ]),
)  # fmt: skip

# Pause, and cancel of some items (§6.6, §6.7).
P = ["pause"]
TWO = [file("1", "big", 300_000), B]
OPEN = [stream("1", BIG, send=250_000, end="open"), {"unfinished": 1}]
THREE = [file("1", "big", 300_000), file("2", "big2", 300_000)]


def pause(*ids, t="t1", reason="user_paused"):
    return say("pause", transfer_id=t, reason=reason, **({"item_ids": list(ids)} if ids else {}))


def does(what, *ids):
    return {"on": "a", "person": {what: list(ids)} if ids else what}


def again(*items):
    """The same delivery, after a restart of the receiver."""
    return [hang_up(), {"restart": True}, meet("a2", caps=P), offer(*items, t="t2", on="a2", **D)]


def both(**results):
    return complete(t="t2", on="a2", **results)


GO_ON = [rest("1", BIG, "$offset"), stream("1", BIG, t="t2", on="a2", offset="$offset")]
KNOWN_B = file("2", "b.txt", blake3=WHOLE)

acceptor(
    "one_is_paused_one_cancelled_and_one_saved", "§6.7",
    meet(caps=P), offer(*THREE, file("3", "c.txt"), **D), accept("1", "2", "3"),
    stream("1", BIG, send=250_000, end="open"), stream("2", BIG, send=250_000, end="open"), {"unfinished": 250_001},
    pause("1"), cancel(item_ids=["2"]), stopped(), stopped(), stream("3"), complete(_1="paused", _2="cancelled", _3="saved"),
    *again(*THREE, file("3", "c.txt", blake3=WHOLE)),
    GO_ON, both(_1="saved", _2="cancelled", _3="saved"),
    files(**{"big": BIG, "c.txt": TEXT}), {"unfinished": 0},
)  # fmt: skip
acceptor("a_pause_of_it_all_keeps_what_arrived", "§6.6", meet(caps=P), offer(*TWO, **D), accept("1", "2"), OPEN, pause(reason="later"), complete(_1="paused", _2="paused"), *again(file("1", "big", 300_000)), GO_ON, both(_1="saved"), IN_BIG, {"unfinished": 0})
acceptor("a_cancel_wins_over_an_earlier_pause", "§6.7", meet(caps=P), offer(*TWO, **D), accept("1", "2"), OPEN, pause("1", "1"), cancel(item_ids=["1", "1"]), stopped(), {"unfinished": 0}, stream("2"), complete(_1="cancelled", _2="saved"), files(**{"b.txt": TEXT}))
acceptor("a_pause_never_brings_back_what_was_cancelled", "§6.7", meet(caps=P), offer(*TWO, **D), accept("1", "2"), OPEN, cancel(item_ids=["1"]), pause("1"), stopped(), stream("2"), complete(_1="cancelled", _2="saved"), *again(file("1", "big", 300_000), KNOWN_B), both(_1="cancelled", _2="saved"), {"unfinished": 0})
acceptor("a_cancel_of_it_all_wins_over_a_paused_item", "§6.7", meet(caps=P), offer(*TWO, **D), accept("1", "2"), OPEN, pause("1"), stopped(), cancel(), complete(_1="cancelled", _2="cancelled"), NOTHING, {"unfinished": 0})
acceptor("a_saved_item_stays_when_it_is_cancelled", "§6.7", meet(caps=P), offer(A, B), accept("1", "2"), stream("1"), {"has_file": {"a.txt": TEXT}}, cancel(item_ids=["1"]), pause("1"), stream("2"), complete(_1="saved", _2="saved"), files(**{"a.txt": TEXT, "b.txt": TEXT}))
acceptor("an_item_is_cancelled_before_its_stream", "§6.7", meet(caps=P), offer(A, B), accept("1", "2"), cancel(item_ids=["1"]), stream("2"), complete(_1="cancelled", _2="saved"), files(**{"b.txt": TEXT}))
acceptor("a_receiver_pauses_one", "§6.6", meet(caps=P), offer(*TWO, **D), accept("1", "2"), OPEN, does("pauses", "1"), hear("pause", transfer_id="t1", reason="user_paused", item_ids=["1"]), stopped(), stream("2"), complete(_1="paused", _2="saved"), *again(file("1", "big", 300_000), KNOWN_B), GO_ON, both(_1="saved", _2="saved"), files(**{"big": BIG, "b.txt": TEXT}))
acceptor("a_pause_and_a_cancel_cross", "§6.7", meet(caps=P), offer(*TWO, **D), accept("1", "2"), OPEN, does("pauses", "1"), cancel(item_ids=["1"]), hear("pause", item_ids=["1"]), stopped(), {"unfinished": 0}, stream("2"), complete(_1="cancelled", _2="saved"), files(**{"b.txt": TEXT}))
acceptor("a_pause_nobody_agreed_on", "§4.3", meet(), offer(A, B), accept("1", "2"), pause("1"), BROKEN, NOTHING)
acceptor("a_pause_of_no_items", "§6.7", meet(caps=P), offer(A, B), accept("1", "2"), say("pause", transfer_id="t1", reason="user_paused", item_ids=[]), BROKEN, NOTHING)
acceptor("a_cancel_of_no_items", "§6.7", meet(caps=P), offer(A, B), accept("1", "2"), cancel(item_ids=[]), BROKEN, NOTHING)
acceptor("a_pause_of_an_item_never_offered", "§6.7", meet(caps=P), offer(A, B), accept("1", "2"), pause("1", "9"), BROKEN, NOTHING)

# A sender without `pause` (§4.3).
acceptor("a_receiver_pauses_one_of_a_minimal_peer", "§4.3", meet(), offer(*TWO, **D), accept("1", "2"), OPEN, does("pauses", "1"), stopped(), stream("2"), complete(_1="paused", _2="saved"), *again(file("1", "big", 300_000), KNOWN_B), GO_ON, both(_1="saved", _2="saved"), files(**{"big": BIG, "b.txt": TEXT}))
acceptor("a_receiver_cancels_one_of_a_minimal_peer", "§4.3", meet(), offer(*TWO, **D), accept("1", "2"), OPEN, does("cancels", "1"), stopped(), {"unfinished": 0}, stream("2"), complete(_1="cancelled", _2="saved"), files(**{"b.txt": TEXT}))
acceptor("a_receiver_pauses_all_of_a_minimal_peer", "§4.3", meet(), offer(CUT_FILE, **D), accept("1"), OPEN, does("pauses"), {"on": "a", "closed": True}, *again(CUT_FILE), GO_ON, both(_1="saved"), IN_BIG)


# The other side hashes what is there, and tells how far it is (§3.4).
def hashed(n):
    return say("progress", "a2", transfer_id="t2", items=[{"id": "1", "phase": "verifying_existing", "bytes_done": 250_000, "bytes_verified": n}])


LONG = {"silence": 40}
acceptor("a_sender_that_tells_how_far_it_is_gets_time", "§3.4", CUT, meet("a2"), offer(CUT_FILE, t="t2", on="a2", **D), rest("1", BIG, "$offset"), hashed(1), LONG, hashed(2), LONG, stream("1", BIG, t="t2", on="a2", offset="$offset"), both(_1="saved"), IN_BIG)
acceptor("a_sender_that_tells_nothing_new_gets_none", "§6.6", CUT, meet("a2"), offer(CUT_FILE, t="t2", on="a2", **D), rest("1", BIG, "$offset"), hashed(1), LONG, hashed(1), LONG, stream("1", BIG, t="t2", on="a2", offset="$offset"), both(_1=NOT_RECEIVED), NOTHING)

HUGE = {"pattern": 8_000_000}  # more than waits on the way when nobody reads it
PAIR = [hear("offer", transfer_id="$t", items=[{"id": "$i", "path": "a.txt"}, {"id": "$j", "path": "big"}]), yes({"id": "$i"}, {"id": "$j"}), get()]


def ends(**pair):
    return say("complete", transfer_id="$t", items=[{"id": f"${k}", "status": v} for k, v in pair.items()])


def pair(big):
    return {"report": {"items": {"a.txt": "saved", "big": big}, "cancelled": False}}


def huge(name, rule, *steps):
    scenario(name, "initiator", rule, steps, files={"huge": HUGE})


ALL_HUGE = [offered("huge", 8_000_000), yes()]
SHORT = [get(HUGE, short=True), told("failed", reason="not_received"), DONE]
initiator("the_receiver_pauses_one", "§6.6", start(hello(P), send=["a.txt", "big"]), PAIR, say("pause", transfer_id="$t", reason="storage_pressure", item_ids=["$j"]), ends(i="saved", j="paused"), DONE, pair("paused"))
initiator("the_receiver_cancels_one", "§6.7", start(hello(P), send=["a.txt", "big"]), PAIR, say("cancel", transfer_id="$t", reason="user_cancelled", item_ids=["$j"]), ends(i="saved", j="cancelled"), DONE, pair("cancelled"))
initiator("a_sender_pauses_one", "§6.6", start(hello(P), send=["a.txt", "big"]), PAIR, does("pauses", "$j"), hear("pause", transfer_id="$t", reason="user_paused", item_ids=["$j"]), ends(i="saved", j="paused"), DONE, pair("paused"))
initiator("a_sender_cancels_one", "§6.7", start(hello(P), send=["a.txt", "big"]), PAIR, does("cancels", "$j"), hear("cancel", transfer_id="$t", reason="user_cancelled", item_ids=["$j"]), ends(i="saved", j="cancelled"), DONE, pair("cancelled"))
huge("a_sender_pauses_it_all", "§6.6", start(hello(P), send=["huge"]), ALL_HUGE, does("pauses"), hear("pause", transfer_id="$t", reason="user_paused", item_ids=None), told("paused"), DONE, report("paused", "huge", cancelled=False))
huge("a_sender_cancels_what_it_paused", "§6.7", start(hello(P), send=["huge"]), ALL_HUGE, does("pauses"), hear("pause", transfer_id="$t", item_ids=None), does("cancels"), hear("cancel", transfer_id="$t", item_ids=None), told("cancelled"), DONE, report("cancelled", "huge", cancelled=True))
initiator("a_pause_the_receiver_may_not_send", "§4.3", start(), offered(), yes(), get(), say("pause", transfer_id="$t", reason="user_paused"), BROKEN, report("unconfirmed"))

# A receiver without `pause` (§4.3).
huge("a_sender_pauses_one_at_a_minimal_peer", "§4.3", start(send=["huge"]), ALL_HUGE, does("pauses", "$i"), SHORT, report("paused", "huge", cancelled=False))
huge("a_sender_cancels_one_at_a_minimal_peer", "§4.3", start(send=["huge"]), ALL_HUGE, does("cancels", "$i"), SHORT, report("cancelled", "huge", cancelled=False))
huge("a_sender_pauses_all_at_a_minimal_peer", "§4.3", start(send=["huge"]), ALL_HUGE, does("pauses"), DONE, report("paused", "huge", cancelled=False))

# Both with ranges (§7.4).
P_BAO = [*BAO, *P]
HELD = [*meet(caps=P_BAO), offer(BIG_ITEM, B, **D), hear("accept", transfer_id="t1", items=[{"id": "1", "ranges": "*"}, {"id": "2"}]), send_ranges(group=5, times=1, cut=40_000, hold=True), {"unfinished": 1}]
acceptor("a_file_in_ranges_is_paused", "§6.6", HELD, pause("1"), stopped(), stream("2"), complete(_1="paused", _2="saved"), hang_up(), {"restart": True}, ranged("t2", "a2"), send_ranges(t="t2", on="a2"), complete(t="t2", on="a2", _1="saved"), files(**{"big": BIG, "b.txt": TEXT}), {"unfinished": 0})
acceptor("a_file_in_ranges_is_cancelled", "§6.7", HELD, cancel(item_ids=["1"]), stopped(), {"unfinished": 0}, stream("2"), complete(_1="cancelled", _2="saved"), files(**{"b.txt": TEXT}))
initiator("ranges_asked_for_after_a_pause_are_not_sent", "§6.6", offer_ranges(P_BAO), LAST, get(BIG, range=[18, 19]), say("pause", transfer_id="$t", reason="user_paused", item_ids=["$i"]), more([0, 18]), told("paused"), DONE, report("paused", "big", cancelled=False))

# Tokens (§8). A bad path loses the item, so a good proof gets as far as "unsupported".
NONE_FITS = file("1", "../a")
INVALID = [decline("token_invalid", transfer_id=t) for t in ("t1", "t2", "t3", "t4", "t5", "t6")]
IN_FOLDER = files(**{"in/a.txt": TEXT})


def arrives(t="t1", on="a", **more):
    steps = [offer(A, t=t, auth=prove(t), **more), accept("1", t=t), stream("1", t=t), complete(t=t, _1="saved")]
    return [step | {"on": on} for step in steps]


def meets(on):
    return [step | {"on": on} for step in meet(caps=["token"])]


acceptor("a_token_opens_its_folder", "§8.2", meet(caps=["token"]), arrives(), IN_FOLDER, **pushes())
acceptor(
    "a_proof_is_for_one_operation", "§8.3", meet(caps=["token"]),
    offer(A, auth=prove("t2")), INVALID[0], offer(A, t="t2", auth=prove("t2", stream=4)), INVALID[1],
    offer(A, t="t3", auth=prove("t3", operation="fetch")), INVALID[2], offer(A, t="t4", auth=prove("t4", swapped=True)), INVALID[3],
    offer(A, t="t5", auth=prove("t5", challenge="5f" * 32)), INVALID[4],
    offer(A, t="t6", auth=prove("t6", direction="acceptor_to_initiator")), INVALID[5],
    {"asked": 0}, arrives("t7"), IN_FOLDER, **pushes(),
)  # fmt: skip
acceptor("a_proof_of_the_wrong_form", "§3.3", meet(caps=["token"]), offer(A, auth=prove(mac="é" * 64)), INVALID[0], {"asked": 0}, arrives("t2"), IN_FOLDER, **pushes())
acceptor("a_proof_is_not_good_twice", "§8.3", meet(caps=["token"]), offer(NONE_FITS, auth=prove()), decline("unsupported", transfer_id="t1"), offer(A, t="t2", auth=prove("t1")), INVALID[1], offer(A, auth=prove()), BROKEN, {"asked": 0}, NOTHING, **pushes())
acceptor("a_proof_without_the_capability", "§4.3", meet(), offer(A, auth=prove()), INVALID[0], {"asked": 0}, **pushes())
acceptor("a_pull_token_does_not_push", "§8.3", meet(caps=["token"]), offer(A, auth=prove()), INVALID[0], {"asked": 0}, unknown_peers="refuse", tokens={"token": {"grant": "pull", "target": "album"}}, share={"album": {"files": {"a.txt": TEXT}}})
acceptor("an_expired_token", "§8.3", meet(caps=["token"]), offer(A, auth=prove()), decline("token_expired", transfer_id="t1"), {"asked": 0}, **pushes(expired=True))
acceptor("a_revoked_token", "§8.4", meet(caps=["token"]), {"revoke": "token"}, offer(A, auth=prove()), INVALID[0], {"asked": 0}, **pushes())
acceptor("revoking_ends_an_offer_that_waits", "§8.4", meet(caps=["token"]), offer(A, auth=prove()), {"asked": 1}, {"revoke": "token"}, INVALID[0], NOTHING, person="waits", **pushes())
acceptor("revoking_stops_what_runs", "§8.4", meet(caps=["token"]), offer(file("1", "big", 300_000), auth=prove()), accept("1"), stream("1", BIG, send=200_000, end="open"), {"unfinished": 1}, {"revoke": "token"}, hear("cancel", transfer_id="t1", item_ids=None), complete(_1="cancelled"), NOTHING, **pushes())
acceptor(
    "a_use_is_one_delivery", "§8.4",
    meet(caps=["token"]), arrives(delivery_id="d"), hang_up(), {"restart": True},
    # Again, as after a lost receipt: no new use, no second copy, and nobody is asked.
    meets("a2"), offer(file("1", "a.txt", blake3=WHOLE), auth=prove(), delivery_id="d") | {"on": "a2"}, complete(_1="saved") | {"on": "a2"}, {"on": "a2", "hang_up": True},
    # Its use pays for no other files, and for no other delivery or peer.
    meets("a3"), offer(B, auth=prove(), delivery_id="d") | {"on": "a3"}, decline("delivery_conflict", transfer_id="t1") | {"on": "a3"},
    offer(A, t="t2", auth=prove("t2"), delivery_id="e") | {"on": "a3"}, decline("token_used_up", transfer_id="t2") | {"on": "a3"},
    meets("b"), offer(A, auth=prove(), delivery_id="d") | {"on": "b"}, decline("token_used_up", transfer_id="t1") | {"on": "b"},
    IN_FOLDER, **pushes(max_uses=1),
)  # fmt: skip
acceptor("a_declined_offer_gives_the_use_back", "§8.4", meet(caps=["token"]), offer(A, auth=prove()), {"asked": 1}, cancel(), {"on": "a", "closed": True}, {"person": "yes"}, meets("a2"), arrives(on="a2"), IN_FOLDER, person="waits", **pushes(max_uses=1))

CUT_PUSH = [*meet(caps=["token"]), offer(CUT_FILE, auth=prove(), **D), accept("1"), stream("1", BIG, send=250_000, end="open"), {"unfinished": 1}, hang_up()]
acceptor("a_cut_push_goes_on_for_the_same_use", "§8.4", CUT_PUSH, {"restart": True}, meets("a2"), offer(CUT_FILE, t="t2", on="a2", auth=prove("t2"), **D), rest("1", BIG, "$offset"), stream("1", BIG, t="t2", on="a2", offset="$offset"), complete(t="t2", on="a2", _1="saved"), files(**{"in/big": BIG}), {"unfinished": 0}, **pushes(max_uses=1))
acceptor("a_revoked_token_does_not_go_on", "§8.4", CUT_PUSH, {"revoke": "token"}, meets("a2"), offer(CUT_FILE, t="t2", on="a2", auth=prove("t2"), **D), INVALID[1] | {"on": "a2"}, {"asked": 1}, NOTHING, **pushes())

# --- Offers in pages (§6.5)

PAGED = ["paged_manifest"]
ONE_EACH = {"caps": PAGED, "limits": {"max_items_per_page": 1}}
C = {"id": "3", "kind": "dir", "path": "c"}
E = file("4", "e.txt")


def digest_of(items):
    """The digest of a manifest, as the runner makes it from the bytes that go into it."""
    data = b"peerdrop/snapshot/v2\0" + struct.pack(">Q", len(items))
    for item in items:
        for name in ("id", "kind", "path"):
            text = item[name].encode()
            data += struct.pack(">H", len(text)) + text
        for name in ("size", "modified_ms"):
            data += b"\0" if item.get(name) is None else b"\1" + struct.pack(">Q", item[name])
    return {"$digest_of": {"hex": data.hex()}, "length": len(data)}


def paged(*items, size=1, t="t1", on="a", auth=None, **wrong):
    """One `say` for each page, the first of delivery `d1`. `wrong`: what the manifest says instead."""
    chunks = [items[i : i + size] for i in range(0, len(items), size)]
    manifest = {"pages": len(chunks), "total_items": len(items), "total_bytes": sum(i.get("size", 0) for i in items), "snapshot_blake3": digest_of(items)}
    first = {"delivery_id": "d1", "manifest": manifest | wrong} | ({"auth": auth} if auth else {})
    return [offer(*c, t=t, on=on, **({} if n else first), page_index=n, first_item=n * size) for n, c in enumerate(chunks)]


def ack(page, next_item, t="t1", on="a"):
    return hear("manifest_ack", on, transfer_id=t, page_index=page, next_item=next_item)


def in_pages(kind, offered, pages, t="t1", on="a"):
    """The pages of an answer about the items `offered`."""
    head = {"transfer_id": t, "delivery_id": "d1", "snapshot_blake3": digest_of(offered), "total_pages": len(pages)}
    return [hear(kind, on, **head, page_index=n, items=page) for n, page in enumerate(pages)]


def want(*items):
    return [{"id": i, "offset": None} for i in items]


def saved(*items):
    return [{"id": i, "status": "saved"} for i in items]


THREE = [A, B, C]
p = paged(*THREE)
acceptor(
    "an_offer_in_pages", "§6.5",
    meet(**ONE_EACH), p[0], ack(0, 1), say("progress", transfer_id="t1", phase="waiting_consent"), p[1], ack(1, 2), {"asked": 0}, p[2], ack(2, 3),
    in_pages("accept", THREE, [want("1"), want("2"), want("3")]), {"asked": 1}, stream("1"), stream("2"),
    in_pages("complete", THREE, [saved("1"), saved("2"), saved("3")]), files(**{"a.txt": TEXT, "b.txt": TEXT}),
)  # fmt: skip
acceptor("a_manifest_of_one_page", "§6.5", meet(caps=PAGED), paged(*THREE, size=3), ack(0, 3), in_pages("accept", THREE, [want("1", "2", "3")]), stream("2"), stream("1"), in_pages("complete", THREE, [saved("1", "2", "3")]), files(**{"a.txt": TEXT, "b.txt": TEXT}))
acceptor("a_later_page_without_the_first", "§6.5", meet(caps=PAGED), p[1], BROKEN, {"asked": 0})
acceptor("a_page_with_more_items_than_agreed", "§4.5", meet(**ONE_EACH), paged(*THREE, size=2)[0], BROKEN, {"asked": 0})
acceptor("a_manifest_of_too_many_items", "§6.5", meet(caps=PAGED, limits={"max_total_items": 2}), p[0], decline("too_large", transfer_id="t1"), {"asked": 0})
acceptor("more_items_than_the_total", "§4.5", meet(caps=PAGED, limits={"max_total_items": 2}), offer(*THREE), BROKEN, {"asked": 0})
acceptor("a_manifest_of_too_many_bytes", "§6.5", meet(caps=PAGED, limits={"max_transfer_bytes": 9}), p[0], decline("too_large", transfer_id="t1"), {"asked": 0})
acceptor("a_proof_on_a_manifest_is_never_ignored", "§4.3", meet(caps=["token", *PAGED]), paged(*THREE, auth=PROOF)[0], decline("token_invalid", transfer_id="t1"), {"asked": 0})
proven = paged(A, B, auth=prove())
acceptor(
    "a_token_opens_its_folder_to_an_offer_in_pages", "§6.5",
    meet(caps=["token", *PAGED]), proven[0], ack(0, 1), {"asked": 0}, proven[1], ack(1, 2),
    in_pages("accept", [A, B], [want("1", "2")]), stream("1"), stream("2"), in_pages("complete", [A, B], [saved("1", "2")]), hang_up(),
    # One use for all its pages, and none is left.
    meets("a2"), offer(A, t="t2", on="a2", auth=prove("t2"), delivery_id="e"), decline("token_used_up", "a2", transfer_id="t2"),
    files(**{"in/a.txt": TEXT, "in/b.txt": TEXT}), **pushes(max_uses=1),
)  # fmt: skip
acceptor("a_token_revoked_between_two_pages", "§8.4", meet(caps=["token", *PAGED]), proven[0], ack(0, 1), {"revoke": "token"}, proven[1], ack(1, 2), INVALID[0], {"asked": 0}, NOTHING, **pushes())
for name, pages in [
    ("with_more_items_than_declared", paged(A, B, total_items=1, pages=2)),
    ("with_fewer_items_than_declared", paged(A, B, total_items=3)),
    ("with_more_bytes_than_declared", paged(A, B, total_bytes=9)),
    ("with_fewer_bytes_than_declared", paged(A, B, total_bytes=11)),
    ("with_an_id_again", paged(A, file("1", "b.txt"))),
    ("with_an_id_out_of_order", paged(A, file("0", "b.txt"))),
    ("with_a_path_again", paged(A, file("2", "a.txt"))),
    ("with_a_file_in_the_place_of_a_folder", paged(A, file("2", "a.txt/b"))),
    ("with_a_length_nobody_knows", paged(A, {"id": "2", "kind": "file", "path": "b"})),
    ("that_is_not_in_the_digest", paged(A, B, snapshot_blake3="00" * 32)),
    ("out_of_turn", [p[0], p[2]]),
]:
    # One item too many shows as soon as page 0 says that more pages follow.
    early = name == "with_more_items_than_declared"
    steps = [pages[0]] if early else [pages[0], ack(0, 1), pages[1]]
    acceptor(f"a_later_page_{name}", "§6.5", meet(caps=PAGED), steps, decline("manifest_invalid", transfer_id="t1"), {"asked": 0}, NOTHING)
acceptor("a_cancel_between_two_pages", "§6.7", meet(caps=PAGED), p[0], ack(0, 1), cancel(), {"on": "a", "closed": True}, {"asked": 0}, NOTHING)

FOUR = [A, B, C, E]
CUT_LIST = [*meet(caps=PAGED), *(step for n, page in enumerate(paged(*FOUR)[:3]) for step in (page, ack(n, n + 1))), hang_up()]
# The crash cuts it off: a stranger's pages go with a connection that ends first (#60).
CRASHED = CUT_LIST[:-1]
again, bigger = paged(*FOUR, t="t2", on="a2"), paged(*FOUR, size=2, t="t2", on="a2")
ALL_FOUR = [
    *in_pages("accept", FOUR, [want("1", "2", "3", "4")], t="t2", on="a2"), *(stream(i, t="t2", on="a2") for i in "124"),
    *in_pages("complete", FOUR, [saved("1", "2", "3", "4")], t="t2", on="a2"), files(**{"a.txt": TEXT, "b.txt": TEXT, "e.txt": TEXT}),
]  # fmt: skip
acceptor("a_cut_manifest_goes_on_after_a_restart", "§6.5", CRASHED, {"restart": True}, meet("a2", caps=PAGED), again[0], ack(0, 3, "t2", "a2"), again[3], ack(3, 4, "t2", "a2"), ALL_FOUR)
acceptor("a_cut_manifest_goes_on_in_other_pages", "§6.5", CRASHED, {"restart": True}, meet("a2", caps=PAGED), bigger[0], ack(0, 3, "t2", "a2"), bigger[1], ack(1, 4, "t2", "a2"), ALL_FOUR)
acceptor("another_peer_never_hears_of_a_cut_manifest", "§6.5", CUT_LIST, meet("b", caps=PAGED), paged(*FOUR, t="t2", on="b")[0], ack(0, 1, "t2", "b"))
STOPPED = [file("1", "big", 300_000), file("2", "big2", 300_000), file("3", "c.txt")]
acceptor(
    "items_of_an_offer_in_pages_are_paused_and_cancelled", "§6.7",
    meet(caps=[*PAGED, "pause"], limits={"max_items_per_page": 1}),
    *(step for n, page in enumerate(paged(*STOPPED)) for step in (page, ack(n, n + 1))),
    in_pages("accept", STOPPED, [want("1"), want("2"), want("3")]),
    stream("1", BIG, send=250_000, end="open"), stream("2", BIG, send=250_000, end="open"), {"unfinished": 250_001},
    say("pause", transfer_id="t1", reason="user_paused", item_ids=["1"]), cancel(item_ids=["2"]), stopped(), stopped(), stream("3"),
    in_pages("complete", STOPPED, [[{"id": "1", "status": "paused"}], [{"id": "2", "status": "cancelled"}], saved("3")]),
    files(**{"c.txt": TEXT}),
)  # fmt: skip
acceptor("a_retry_in_pages_names_every_item", "§9.4", meet(caps=PAGED), paged(A, B, size=2), ack(0, 2), in_pages("accept", [A, B], [want("1", "2")]), stream("1"), stream("2"), in_pages("complete", [A, B], [saved("1", "2")]), hang_up(), meet("a2", caps=PAGED), paged(A, t="t2", on="a2"), ack(0, 1, "t2", "a2"), decline("delivery_conflict", "a2", transfer_id="t2"), {"file_count": 2})
MIXED = [CUT_FILE, file("2", "b.txt", blake3=WHOLE)]
one_each, together = paged(*MIXED), paged(*MIXED, size=2, t="t2", on="a2")
GOES_ON = {"id": "1", "offset": "$offset", "prefix_blake3": {"$digest_of": BIG, "length": "$offset"}}
acceptor(
    "a_cut_file_goes_on_in_a_retry_with_other_pages", "§9.4",
    meet(caps=PAGED), one_each[0], ack(0, 1), one_each[1], ack(1, 2), in_pages("accept", MIXED, [want("1", "2")]),
    stream("2"), stream("1", BIG, send=250_000), in_pages("complete", MIXED, [[{"id": "1", **NOT_RECEIVED}, *saved("2")]]), hang_up(), {"restart": True},
    meet("a2", caps=PAGED), together[0], ack(0, 2, "t2", "a2"), in_pages("accept", MIXED, [[GOES_ON]], t="t2", on="a2"),
    stream("1", BIG, t="t2", on="a2", offset="$offset"), in_pages("complete", MIXED, [saved("1", "2")], t="t2", on="a2"),
    files(**{"big": BIG, "b.txt": TEXT}),
)  # fmt: skip

TWO = start(hello(PAGED, limits={"max_items_per_page": 1}), send=["a.txt", "big"])


def page_of_two(n, auth=None):
    path, size, id = [("a.txt", 5, "$i"), ("big", 300_000, "$j")][n]
    manifest = {"pages": 2, "total_items": 2, "total_bytes": 300_005, "snapshot_blake3": "$s"}
    first = {"manifest": None} if n else {"manifest": manifest, "delivery_id": "$d"}
    return hear("offer", transfer_id="$t", auth=None if n else auth, **first, page_index=n, first_item=n, items=[{"id": id, "kind": "file", "path": path, "size": size}])


def acked(page, next_item):
    return say("manifest_ack", transfer_id="$t", page_index=page, next_item=next_item)


def part(kind, n, total, *items, **more):
    return say(kind, **({"transfer_id": "$t", "delivery_id": "$d", "snapshot_blake3": "$s", "page_index": n, "total_pages": total} | more), items=list(items))


def both(a, big, **more):
    return {"report": {"items": {"a.txt": a, "big": big}, **more}}


SENT = [*TWO, page_of_two(0), acked(0, 1), page_of_two(1), acked(1, 2)]
FIRST, SECOND = {"id": "$i", "status": "saved"}, {"id": "$j", "status": "skipped"}
NEITHER = both("not_delivered", "not_delivered")
initiator("files_are_sent_in_pages", "§6.5", SENT, part("accept", 0, 1, {"id": "$i"}), get(), part("complete", 0, 2, FIRST), say("progress", transfer_id="$t", phase="waiting_consent"), part("complete", 1, 2, SECOND), DONE, both("saved", "skipped"))
initiator(
    "a_token_is_proved_on_the_first_page", "§6.5", start(hello(["token", *PAGED], limits={"max_items_per_page": 1}), send=["a.txt", "big"], token="token"),
    page_of_two(0, {"$proof": {"token": "token", "operation": "offer", "transfer_id": "$t", "challenge": "5f" * 32}}), acked(0, 1), page_of_two(1), acked(1, 2),
    part("accept", 0, 1, {"id": "$i"}), get(), part("complete", 0, 2, FIRST), part("complete", 1, 2, SECOND), DONE, both("saved", "skipped"),
    tokens={"token": {"grant": "push", "target": "in"}},
)  # fmt: skip
initiator("no_page_is_sent_that_the_receiver_has", "§6.5", TWO, page_of_two(0), acked(0, 2), part("complete", 0, 2, FIRST), part("complete", 1, 2, {"id": "$i"} | {"status": "saved"}), BROKEN, both("saved", "unconfirmed"))
initiator("a_decline_between_two_pages", "§6.5", TWO, page_of_two(0), say("decline", transfer_id="$t", reason="manifest_invalid"), DONE, both("not_delivered", "not_delivered", declined="manifest_invalid"))
for name, message in [
    ("of_another_page", acked(1, 2)),
    ("of_less_than_the_page", acked(0, 0)),
    ("of_more_than_there_is", acked(0, 3)),
]:
    initiator(f"an_acknowledgement_{name}", "§6.5", TWO, page_of_two(0), message, BROKEN, NEITHER)
# Only the ack of page 0 may jump (§6.5): a later one names the end of its page.
THREE_PAGES = start(hello(PAGED, limits={"max_items_per_page": 1}), send=["a.txt", "big", "empty"])
initiator(
    "an_acknowledgement_of_a_later_page_that_jumps", "§6.5", THREE_PAGES,
    hear("offer", transfer_id="$t", page_index=0, first_item=0, items="*"), acked(0, 1),
    hear("offer", transfer_id="$t", page_index=1, first_item=1, items="*"), acked(1, 3),
    BROKEN, {"report": {"items": {"a.txt": "not_delivered", "big": "not_delivered", "empty": "not_delivered"}}},
)  # fmt: skip
for name, message in [
    ("without_pages", yes()),
    ("of_other_items", part("accept", 0, 1, {"id": "$i"}, snapshot_blake3="00" * 32)),
    ("that_starts_with_page_1", part("accept", 1, 2, {"id": "$i"})),
]:
    initiator(f"an_accept_{name}", "§6.5", SENT, message, BROKEN, NEITHER)
initiator("an_accept_out_of_order", "§6.5", SENT, part("accept", 0, 2, {"id": "$j"}), part("accept", 1, 2, {"id": "$i"}), BROKEN, NEITHER)
initiator("a_page_of_results_that_never_comes", "§6.5", SENT, part("complete", 0, 2, FIRST), {"on": "a", "finish": True}, both("saved", "unconfirmed"))
# A retry, as an earlier attempt may have brought what nobody speaks of.
AGAIN = start(hello(PAGED, limits={"max_items_per_page": 1}), send=["a.txt", "big"], delivery="d1")
initiator("a_result_that_is_not_in_any_page", "§6.5", AGAIN, SENT[len(TWO):], part("accept", 0, 1, {"id": "$i"}), get(), part("complete", 0, 1, FIRST), BROKEN, both("unconfirmed", "unconfirmed"))
initiator("a_cancel_while_pages_are_sent", "§6.7", TWO, page_of_two(0), STOP, both("cancelled", "cancelled", cancelled=True))

# --- Fetching (§6.9)

ASKS = ["token", "fetch"]


def shares(**limits):
    """Setup: `token` opens a share of one file."""
    return {"tokens": {"token": {"grant": "pull", "target": "album"} | limits}, "share": {"album": {"files": {"a.txt": TEXT}}}}


def fetch(t="t1", on="a", **more):
    return say("fetch", on, transfer_id=t, **more)


def by_token(t="t1", on="a", **more):
    return fetch(t, on, auth=prove(t, operation="fetch"), **more)


def given(t="t1", on="a", d="$d", path="a.txt", size=5):
    """The `offer` that answers a `fetch`. The proof of that covers it."""
    return hear("offer", on, transfer_id=t, delivery_id=d, auth=None, manifest=None, items=[{"id": "$i", "kind": "file", "path": path, "size": size}])


def taken(t="t1", on="a", content=TEXT):
    """The script takes it all, and the file sender ends the session (§4.2)."""
    return [
        say("accept", on, transfer_id=t, items=[{"id": "$i"}]),
        {"on": on, "receive": {"transfer_id": t, "item": "$i", "content": content}},
        say("complete", on, transfer_id=t, items=[{"id": "$i", "status": "saved"}]), closed(on, 0),
    ]  # fmt: skip


def asks(on):
    return meet(on, caps=ASKS)


def no(reason, t="t1", on="a"):
    return decline(reason, on, transfer_id=t)


acceptor("a_share_is_fetched_with_its_token", "§6.9", asks("a"), by_token(), given(), taken(), {"asked": 0}, **shares())
acceptor("a_share_is_not_open_without_its_token", "§6.9", asks("a"), fetch(), no("unauthorized"), by_token("t2"), given("t2"), taken("t2"), **shares())
acceptor(
    "a_proof_is_for_one_fetch", "§8.3", asks("a"),
    fetch(auth=prove("t2", operation="fetch")), no("token_invalid"),
    fetch("t2", auth=prove("t2")), no("token_invalid", "t2"),
    fetch("t3", auth=prove("t3", operation="fetch", stream=4)), no("token_invalid", "t3"),
    fetch("t4", auth=prove("t4", operation="fetch", swapped=True)), no("token_invalid", "t4"),
    fetch("t5", auth=prove("t5", operation="fetch", challenge="5f" * 32)), no("token_invalid", "t5"),
    fetch("t6", auth=prove("t6", operation="fetch", direction="acceptor_to_initiator")), no("token_invalid", "t6"),
    fetch("t7", auth=PROOF), no("token_invalid", "t7"),
    by_token("t8"), given("t8"), taken("t8"), **shares(),
)  # fmt: skip
NOT_WANTED = say("decline", transfer_id="t1", reason="user_declined")
acceptor("a_fetch_is_not_good_twice", "§8.3", asks("a"), by_token(), given(), NOT_WANTED, fetch("t2", auth=prove("t1", operation="fetch")), no("token_invalid", "t2"), by_token(), BROKEN, **shares())
acceptor("a_fetch_with_a_proof_nobody_agreed_on", "§4.3", meet(caps=["fetch"]), by_token(), no("token_invalid"), **shares())
acceptor("a_push_token_does_not_fetch", "§8.3", asks("a"), by_token(), no("token_invalid"), **pushes())
acceptor("an_expired_pull_token", "§8.3", asks("a"), by_token(), no("token_expired"), **shares(expired=True))
acceptor("a_revoked_pull_token", "§8.4", asks("a"), {"revoke": "token"}, by_token(), no("token_invalid"), **shares())
acceptor("revoking_takes_back_what_was_offered", "§8.4", asks("a"), by_token(), given(), {"revoke": "token"}, hear("cancel", transfer_id="t1", item_ids=None), DONE, **shares())
acceptor(
    "a_use_is_one_fetched_delivery", "§8.4",
    asks("a"), by_token(), given(), taken(), {"restart": True},
    # Again, as after a lost receipt: no new use.
    asks("a2"), by_token("t2", "a2", delivery_id="$d"), given("t2", "a2"), say("complete", "a2", transfer_id="t2", items=[{"id": "$i", "status": "saved"}]), closed("a2", 0),
    # Its use pays for no other delivery, and for no other peer.
    asks("a3"), by_token("t3", "a3"), no("token_used_up", "t3", "a3"),
    asks("b"), by_token("t4", "b", delivery_id="$d"), no("token_used_up", "t4", "b"), **shares(max_uses=1),
)  # fmt: skip
acceptor(
    "a_cut_fetch_goes_on_for_the_same_use", "§6.9",
    asks("a"), by_token(), given(), say("accept", transfer_id="t1", items=[{"id": "$i"}]), {"on": "a", "receive": {"transfer_id": "t1", "item": "$i", "content": TEXT}}, hang_up(), {"restart": True},
    asks("a2"), by_token("t2", "a2", delivery_id="$d"), given("t2", "a2"),
    say("accept", "a2", transfer_id="t2", items=[{"id": "$i", "offset": 3, "prefix_blake3": {"$digest_of": TEXT, "length": 3}}]),
    {"on": "a2", "receive": {"transfer_id": "t2", "item": "$i", "content": TEXT, "offset": 3, "or_whole": True}},
    say("complete", "a2", transfer_id="t2", items=[{"id": "$i", "status": "saved"}]), closed("a2", 0),
    asks("a3"), by_token("t3", "a3"), no("token_used_up", "t3", "a3"), **shares(max_uses=1),
)  # fmt: skip
acceptor("a_lost_offer_is_made_again", "§8.4", asks("a"), by_token(), given(), hang_up(), {"restart": True}, asks("a2"), by_token("t2", "a2", delivery_id="$d"), given("t2", "a2"), taken("t2", "a2"), **shares(max_uses=1))
acceptor("a_share_that_is_declined_gives_the_use_back", "§8.4", asks("a"), by_token(), given(), NOT_WANTED, fetch("t2"), no("unauthorized", "t2"), asks("b"), by_token(on="b"), given(on="b", d="$e"), taken(on="b"), **shares(max_uses=1))
CHANGED = [asks("a"), by_token(), given(), taken(), {"change": {"a.txt": {"text": "hello!"}}}, asks("a2"), by_token("t2", "a2", delivery_id="$d")]
acceptor("a_changed_share_is_another_delivery", "§6.9", *CHANGED, given("t2", "a2", d="$e", size=6), taken("t2", "a2", {"text": "hello!"}), **shares())
acceptor("a_changed_share_needs_another_use", "§8.4", *CHANGED, no("token_used_up", "t2", "a2"), **shares(max_uses=1))
acceptor(
    "a_share_is_offered_in_pages", "§6.9", meet(caps=[*ASKS, *PAGED], limits={"max_items_per_page": 1}), by_token(),
    hear("offer", transfer_id="t1", delivery_id="$d", auth=None, page_index=0, first_item=0, manifest={"pages": 2, "total_items": 2, "total_bytes": 7, "snapshot_blake3": "$s"}, items=[{"id": "$i"}]), say("manifest_ack", transfer_id="t1", page_index=0, next_item=1),
    hear("offer", transfer_id="t1", auth=None, page_index=1, first_item=1, manifest=None, items=[{"id": "$j"}]), say("manifest_ack", transfer_id="t1", page_index=1, next_item=2),
    NOT_WANTED, by_token("t2"), hear("offer", transfer_id="t2", page_index=0, items=[{"id": "$i"}]),
    **shares() | {"share": {"album": {"files": {"a.txt": TEXT}, "text": "hi"}}},
)  # fmt: skip


def fetches(*caps, token="token", **more):
    return start(hello(caps), send=[], fetch=True, token=token, **more)


def fetched(d=None, auth=True):
    proof = {"token": "token", "operation": "fetch", "transfer_id": "$t", "challenge": "5f" * 32}
    return hear("fetch", transfer_id="$t", delivery_id=d, auth={"$proof": proof} if auth else None)


def puller(name, rule, *steps):
    initiator(name, rule, *steps, tokens=shares()["tokens"])


GOT = [accept("1", t="$t"), stream("1", t="$t"), complete(t="$t", _1="saved"), hang_up()]
puller("a_fetch_by_token", "§6.9", fetches(*ASKS), fetched(), offer(A, t="$t", **D), GOT, IN_A, report("saved"))
puller("a_fetch_of_an_open_share", "§6.9", fetches(*ASKS, token=None), fetched(auth=False), offer(A, t="$t"), GOT, IN_A, report("saved"))
puller("a_fetch_that_waits_for_a_person", "§6.9", fetches(*RICH), fetched(), say("progress", transfer_id="$t", phase="waiting_consent"), offer(A, t="$t", **D), GOT, IN_A, report("saved"))
puller("a_fetch_that_is_declined", "§6.9", fetches(*ASKS), fetched(), say("decline", transfer_id="$t", reason="token_used_up"), DONE, {"report": {"items": {}, "declined": "token_used_up"}})
NOTHING_ASKED = [DONE, {"report": {"items": {}}}]
puller("a_peer_without_fetch_is_not_asked", "§4.4", fetches("token"), NOTHING_ASKED)
puller("a_minimal_peer_is_not_asked", "§4.4", fetches(token=None), NOTHING_ASKED)
puller("a_fetch_never_drops_its_token", "§4.4", fetches("fetch"), NOTHING_ASKED)
puller("a_fetch_that_gets_another_delivery", "§6.9", fetches(*ASKS, delivery="d1"), fetched("d1"), offer(A, t="$t", delivery_id="d2"), no("user_declined", "$t"), {"on": "a", "finish": True}, {"report": {"items": {}, "other_delivery": True}}, NOTHING)
puller(
    "a_fetch_goes_on_where_it_stopped", "§6.9",
    fetches(*ASKS), fetched(), offer(CUT_FILE, t="$t", **D), accept("1", t="$t"), stream("1", BIG, t="$t", send=250_000, end="open"), {"unfinished": 1}, hang_up(), {"report": {}},
    *(json.loads(json.dumps(step).replace("$t", "$u")) for step in [
        *fetches(*ASKS, delivery="d1"), fetched("d1"), offer(CUT_FILE, t="$t", **D), rest("1", BIG, "$offset", "$t", "a"),
        stream("1", BIG, t="$t", offset="$offset"), complete(t="$t", _1="saved"), hang_up(), IN_BIG, report("saved", "big"),
    ]),
)  # fmt: skip
puller(
    "a_fetch_that_has_everything_says_so", "§9.4",
    fetches(*ASKS), fetched(), offer(A, t="$t", **D), GOT, report("saved"),
    *(json.loads(json.dumps(step).replace("$t", "$u")) for step in [
        *fetches(*ASKS, delivery="d1"), fetched("d1"), offer(file("1", "a.txt", blake3=WHOLE), t="$t", **D), complete(t="$t", _1="saved"), hang_up(), IN_A, report("saved"),
    ]),
)  # fmt: skip
puller(
    "a_fetched_file_comes_in_ranges", "§7.4",
    fetches(*ASKS, *BAO), fetched(), offer(BIG_ITEM, t="$t", **D),
    hear("accept", transfer_id="$t", items=[{"id": "1", "offset": None, "prefix_blake3": None, "ranges": "*"}]),
    send_ranges(t="$t"), complete(t="$t", _1="saved"), hang_up(), IN_BIG, report("saved", "big"),
)  # fmt: skip
for name, answer in [
    ("for_another_request", offer(A, t="t9", **D)),
    ("with_a_proof_of_its_own", offer(A, t="$t", auth=PROOF, **D)),
    ("that_starts_with_page_1", offer(A, t="$t", page_index=1, first_item=1)),
    ("that_is_no_offer", say("accept", transfer_id="$t", items=[{"id": "1"}])),
]:
    puller(f"an_answer_to_a_fetch_{name}", "§6.9", fetches(*ASKS, *PAGED), fetched(), answer, BROKEN, {"report": {"items": {}}}, NOTHING)
q = paged(A, B, t="$t")
puller("a_fetch_is_answered_in_pages", "§6.9", fetches(*ASKS, *PAGED), fetched(), q[0], ack(0, 1, "$t"), q[1], ack(1, 2, "$t"), in_pages("accept", [A, B], [want("1", "2")], t="$t"), stream("1", t="$t"), stream("2", t="$t"), in_pages("complete", [A, B], [saved("1", "2")], t="$t"), hang_up(), files(**{"a.txt": TEXT, "b.txt": TEXT}), {"report": {"items": {"a.txt": "saved", "b.txt": "saved"}}})

# What the receiver remembers (§9.3), one attempt at a time (§9.4), and asking about it (§9.5).
CHECKS = ["delivery"]
NOW = file("1", "a.txt", blake3=WHOLE)


def check(state, items=None, on="a2", **pages):
    return [say("delivery_check", on, delivery_id="d1"), hear("delivery_status", on, delivery_id="d1", state=state, items=items, **pages)]


acceptor("a_result_outlives_a_crash", "§9.3", SAVED, meet("a2", caps=CHECKS), check("ended", saved("1")), IN_A)
acceptor("what_a_crash_cut_short_is_unknown", "§9.3", meet(), offer(A, file("2", "big", 300_000), **D), accept("1", "2"), stream("1"), {"has_file": {"a.txt": TEXT}}, stream("2", BIG, send=250_000, end="open"), {"unfinished": 1}, {"restart": True}, meet("a2", caps=CHECKS), check("ended", [*saved("1"), {"id": "2", "status": "unknown"}]), IN_A)
acceptor("an_unknown_item_is_taken_again", "§9.4", CUT[:-1], {"restart": True}, meet("a2", caps=CHECKS), check("ended", [{"id": "1", "status": "unknown"}]), offer(CUT_FILE, t="t2", on="a2", **D), hear("accept", "a2", transfer_id="t2", items=[{"id": "1"}]), stream("1", BIG, t="t2", on="a2"), complete(t="t2", on="a2", _1="saved"), IN_BIG, {"file_count": 1})
# The second offer may also be declined as `busy`, so what it hears is left open.
acceptor(
    "two_attempts_at_once_save_one_copy", "§9.4",
    meet(), offer(A, **D), {"asked": 1}, meet("a2", caps=CHECKS), check("active"), offer(NOW, t="t2", on="a2", **D), {"silence": 1}, {"asked": 1},
    {"person": "yes"}, accept("1"), stream("1"), complete(_1="saved"), hang_up(),
    meet("a3", caps=CHECKS), check("ended", saved("1"), "a3"), {"asked": 1}, {"file_count": 1}, IN_A, person="waits",
)  # fmt: skip
acceptor("complete_is_lost_and_the_delivery_is_found", "§9.5", meet(), offer(A, **D), accept("1"), stream("1"), IN_A, hang_up(), meet("a2", caps=CHECKS), check("ended", saved("1")), offer(NOW, t="t2", on="a2", **D), complete(t="t2", on="a2", _1="saved"), {"asked": 1}, {"file_count": 1})
FOUND = {"snapshot_blake3": digest_of(THREE), "total_pages": 3}
acceptor(
    "a_delivery_in_pages_is_found_in_pages", "§9.5",
    meet(**ONE_EACH), paged(*THREE, size=1)[0], ack(0, 1), paged(*THREE)[1], ack(1, 2), paged(*THREE)[2], ack(2, 3),
    in_pages("accept", THREE, [want("1"), want("2"), want("3")]), stream("1"), stream("2"), files(**{"a.txt": TEXT, "b.txt": TEXT}), hang_up(), {"restart": True},
    meet("a2", caps=[*CHECKS, *PAGED], limits={"max_items_per_page": 1}), check("ended", saved("1"), **FOUND, page_index=0, transfer_id=None),
    [hear("delivery_status", "a2", delivery_id="d1", state="ended", items=saved(i), **FOUND, page_index=n) for n, i in [(1, "2"), (2, "3")]],
)  # fmt: skip
acceptor("another_peer_learns_nothing", "§9.5", SAVED, meet("b", caps=CHECKS), check("unknown", on="b"))
acceptor("a_forgotten_delivery_is_unknown", "§9.5", SAVED, {"forget": True}, meet("a2", caps=CHECKS), check("unknown"))
acceptor("a_check_nobody_agreed_on", "§4.3", SAVED, meet("a2"), say("delivery_check", "a2", delivery_id="d1"), closed("a2", code=1))
# --- Several transfers over one connection (§4.2)

MANY = ["multi_transfer"]
TOO_MANY = {"broken": 1}


def opens(n):
    """The script starts an operation: on `a/1`, and so on."""
    return {"on": f"a/{n}", "operation": "opens"}


def send(n, *items, **more):
    return [opens(n), offer(*items, t=f"t{n}", on=f"a/{n}", **more)]


def takes(n, *ids):
    return accept(*ids, t=f"t{n}", on=f"a/{n}")


def data(n, item, content=TEXT, **more):
    return stream(item, content, t=f"t{n}", on=f"a/{n}", **more)


def ends(n, **results):
    """The transfer is over, and so is its control stream, but not the connection."""
    return [complete(t=f"t{n}", on=f"a/{n}", **results), over(n)]


def over(n):
    return [closed(f"a/{n}"), {"on": f"a/{n}", "finish": True}]


GOODBYE = [{"on": "a", "finish": True}, closed(), hang_up()]
BIG_FILE = file("1", "big", 300_000)
HALF = {"send": 200_000, "end": "open"}
C = file("1", "c.txt")
IN_AB = files(**{"a.txt": TEXT, "b.txt": TEXT})
IN_B = files(**{"b.txt": TEXT})


def many(*steps, caps=(), **more):
    return [*meet(caps=[*MANY, *caps], **more), *steps]


acceptor("transfers_run_side_by_side", "§4.2", many(), send(1, A), send(2, B), {"asked": 2}, takes(1, "1"), takes(2, "2"), data(2, "2"), ends(2, _2="saved"), data(1, "1"), ends(1, _1="saved"), GOODBYE, IN_AB)
acceptor(
    "data_streams_of_two_transfers_mixed_up", "§7.1", many(), send(1, BIG_FILE, A | {"id": "2"}), takes(1, "1", "2"), send(2, B, C), takes(2, "1", "2"),
    # The same item ids in both, the last ones first, and one that is no part of its transfer.
    data(1, "1", BIG, **HALF), data(2, "2"), data(1, "2"), data(2, "9", end="open"), {"on": "a/2", "stopped": 0}, data(2, "1"), ends(2, _1="saved", _2="saved"),
    {"on": "a/1", "reset": True}, ends(1, _1=NOT_RECEIVED, _2="saved"), GOODBYE, files(**{"a.txt": TEXT, "b.txt": TEXT, "c.txt": TEXT}),
)  # fmt: skip
acceptor("more_files_while_a_transfer_runs", "§4.2", many(), send(1, BIG_FILE), takes(1, "1"), data(1, "1", BIG, **HALF), {"unfinished": 1}, send(2, A), {"asked": 2}, takes(2, "1"), data(2, "1"), ends(2, _1="saved"), cancel(t="t1", on="a/1"), ends(1, _1="cancelled"), GOODBYE, IN_A, {"unfinished": 0})
acceptor("transfers_one_after_another", "§4.2", many(), *([send(n, f), takes(n, f["id"]), data(n, f["id"]), ends(n, **{f"_{f['id']}": "saved"})] for n, f in ((1, A), (2, B))), GOODBYE, IN_AB)
acceptor("a_no_ends_only_its_stream", "§4.2", many(), send(1, A), decline("user_declined", "a/1", transfer_id="t1"), over(1), send(2, B), decline("user_declined", "a/2", transfer_id="t2"), over(2), GOODBYE, {"asked": 2}, NOTHING, person="no")
acceptor("an_id_of_a_running_transfer_is_used_again", "§4.2", many(), send(1, A), takes(1, "1"), opens(2), offer(B, t="t1", on="a/2"), {"on": "a/2", **TOO_MANY}, data(1, "1"), ends(1, _1="saved"), GOODBYE, {"asked": 1}, IN_A)
acceptor("an_id_of_an_earlier_transfer_is_used_again", "§4.2", many(), send(1, A), takes(1, "1"), data(1, "1"), ends(1, _1="saved"), opens(2), offer(B, t="t1", on="a/2"), {"on": "a/2", **TOO_MANY}, send(3, B), takes(3, "2"), data(3, "2"), ends(3, _2="saved"), GOODBYE, {"asked": 2}, IN_AB)
acceptor("more_transfers_at_once_than_agreed", "§4.2", many(limits={"max_concurrent_transfers": 1}), send(1, A), takes(1, "1"), send(2, B), {"on": "a/2", **TOO_MANY}, data(1, "1"), ends(1, _1="saved"), send(3, B), takes(3, "2"), data(3, "2"), ends(3, _2="saved"), GOODBYE, {"asked": 2}, IN_AB)
acceptor("what_breaks_one_transfer_leaves_the_others", "§3.3", many(), send(1, A), takes(1, "1"), send(2, B), takes(2, "2"), say("accept", "a/1", transfer_id="t1", items=[{"id": "1"}]), {"on": "a/1", **TOO_MANY}, opens(3), say("complete", "a/3", transfer_id="t3", items=[{"id": "1", "status": "saved"}]), {"on": "a/3", **TOO_MANY}, data(2, "2"), ends(2, _2="saved"), GOODBYE, IN_B)
acceptor("a_sender_that_is_lost_leaves_the_others", "§4.2", many(), send(1, BIG_FILE), takes(1, "1"), data(1, "1", BIG, **HALF), {"unfinished": 1}, send(2, B), takes(2, "2"), {"on": "a/1", "finish": True}, closed("a/1"), {"on": "a/1", "stopped": 0}, data(2, "2"), ends(2, _2="saved"), GOODBYE, IN_B, {"unfinished": 1})
acceptor("a_cancel_before_the_answer_ends_only_its_stream", "§6.7", many(), send(1, A), {"asked": 1}, send(2, B), {"asked": 2}, cancel(t="t1", on="a/1"), over(1), {"person": "yes"}, takes(2, "2"), data(2, "2"), ends(2, _2="saved"), GOODBYE, IN_B, person="waits")
acceptor("one_of_two_transfers_is_paused", "§6.6", many(caps=P), send(1, BIG_FILE), takes(1, "1"), data(1, "1", BIG, **HALF), {"unfinished": 1}, send(2, B), takes(2, "2"), {**pause(), "on": "a/1"}, ends(1, _1="paused"), data(2, "2"), ends(2, _2="saved"), GOODBYE, IN_B, {"unfinished": 1})
acceptor("a_message_after_the_hellos_on_stream_0", "§4.2", many(), offer(A), BROKEN, {"asked": 0})
acceptor("a_bad_header_could_be_for_any_transfer", "§7.1", many(), send(1, A), takes(1, "1"), {"on": "a", "stream": {"hex": "50444432ff"}}, BROKEN, NOTHING)
acceptor(
    "each_transfer_proves_its_own_token", "§8.3", many(caps=["token"]),
    send(1, A, auth=prove("t1")), takes(1, "1"), send(2, B, auth=prove("t2")), takes(2, "2"),
    # Made for stream 0, for another transfer, and one that was good already.
    send(3, C, auth=prove("t3", stream=0)), decline("token_invalid", "a/3", transfer_id="t3"), over(3),
    send(4, C, auth=prove("t3")), decline("token_invalid", "a/4", transfer_id="t4"), over(4),
    send(5, C, auth=prove("t2", stream=8)), decline("token_invalid", "a/5", transfer_id="t5"), over(5),
    data(2, "2"), ends(2, _2="saved"), data(1, "1"), ends(1, _1="saved"), GOODBYE, files(**{"in/a.txt": TEXT, "in/b.txt": TEXT}), **pushes(),
)  # fmt: skip


def asks(n, delivery, state, items=None):
    """What became of a delivery, on a control stream of its own."""
    on = f"a/{n}"
    heard = hear("delivery_status", on, delivery_id=delivery, state=state, items=items)
    return [opens(n), say("delivery_check", on, delivery_id=delivery), heard, over(n)]


acceptor(
    "each_transfer_has_its_own_receipt", "§9.3", many(caps=CHECKS),
    send(1, A, delivery_id="d1"), takes(1, "1"), send(2, B, delivery_id="d2"), takes(2, "2"), data(2, "2"), ends(2, _2="saved"),
    asks(3, "d1", "active"), asks(4, "d2", "ended", saved("2")), {"on": "a", "stream": {"transfer_id": "t1", "item": "1", "content": TEXT, "trailer": "wrong"}},
    ends(1, _1=end("failed", "hash_mismatch")), asks(5, "d1", "ended", [{"id": "1", "status": "failed", "reason": "hash_mismatch"}]), asks(6, "d2", "ended", saved("2")), GOODBYE, {"restart": True},
    # The same from another connection, after a crash.
    [s | {"on": s["on"].replace("a", "a2")} for s in flat([many(caps=CHECKS), asks(1, "d2", "ended", saved("2")), asks(2, "d1", "ended", [{"id": "1", "status": "failed", "reason": "hash_mismatch"}])])], IN_B,
)  # fmt: skip
acceptor(
    "shares_are_fetched_side_by_side", "§6.9", many(caps=ASKS),
    opens(1), by_token("t1", "a/1"), given("t1", "a/1", "$d1"), opens(2), by_token("t2", "a/2"), hear("offer", "a/2", transfer_id="t2", items=[{"id": "$j", "path": "a.txt"}]),
    # The first one is given up, which no message says.
    {"on": "a/1", "finish": True}, closed("a/1"),
    say("accept", "a/2", transfer_id="t2", items=[{"id": "$j"}]), {"on": "a/2", "receive": {"transfer_id": "t2", "item": "$j", "content": TEXT}}, say("complete", "a/2", transfer_id="t2", items=[{"id": "$j", "status": "saved"}]), over(2), GOODBYE, **shares(),
)  # fmt: skip

# The implementation connects, for one transfer.
COMES = {"on": "a/1", "operation": "comes"}


def on_its_stream(*steps):
    """Each step on `a/1`, where the implementation started its operation."""
    return [COMES, *({**s, "on": "a/1"} for s in flat(steps))]


# It ends its stream, and then the session, which the script lets it close.
LEAVES = [over(1), closed(), {"on": "a", "finish": True}, DONE]
initiator("a_file_is_sent_on_a_stream_of_its_own", "§4.2", start(hello(MANY)), on_its_stream(offered(), yes(), get(), told("saved")), LEAVES, report("saved"))
initiator("a_proof_names_its_stream", "§8.3", start(hello([*MANY, "token"]), token="token"), on_its_stream(offered(auth={"$proof": {"token": "token", "operation": "offer", "transfer_id": "$t", "challenge": "5f" * 32}}), yes(), get(), told("saved")), LEAVES, report("saved"), tokens={"token": {"grant": "push", "target": "in"}})
initiator("a_no_on_a_stream_of_its_own", "§4.2", start(hello(MANY)), on_its_stream(offered(), say("decline", transfer_id="$t", reason="user_declined")), LEAVES, report("not_delivered", declined="user_declined"))
initiator("a_lost_control_stream_is_a_lost_transfer", "§4.2", start(hello(MANY)), on_its_stream(offered(), yes(), get(), {"finish": True}), closed("a/1"), closed(), {"on": "a", "finish": True}, DONE, report("unconfirmed"))
initiator("an_answer_that_breaks_the_rules_ends_its_stream", "§3.3", start(hello(MANY)), on_its_stream(offered(), say("accept", transfer_id="$t", items=[{"id": "nope"}]), TOO_MANY), closed(), {"on": "a", "finish": True}, DONE, NO)
initiator("a_sender_that_takes_nothing", "§4.2", start(hello([*MANY, *CHECKS])), on_its_stream(offered()), {"on": "a/b", "operation": "opens"}, offer(A, t="t9", on="a/b"), decline("busy", "a/b", transfer_id="t9"), closed("a/b"), {"on": "a/b", "finish": True}, asks("c", "d1", "unknown"), {**yes(), "on": "a/1"}, {**get(), "on": "a/1"}, {**told("saved"), "on": "a/1"}, LEAVES, report("saved"))
puller("a_share_is_fetched_on_a_stream_of_its_own", "§6.9", start(hello([*MANY, *ASKS]), fetch=True, token="token"), on_its_stream(fetched(), offer(A, t="$t", **D), accept("1", t="$t"), stream("1", t="$t"), complete(t="$t", _1="saved")), LEAVES, IN_A, report("saved"))

# One stream at a time shows the order in which the sender starts the files.
initiator(
    "the_sender_keeps_the_order_of_accept", "§6.4", start(hello(limits={"max_concurrent_streams": 1}), send=["a.txt", "big"]),
    hear("offer", transfer_id="$t", items=[{"id": "$i", "path": "a.txt"}, {"id": "$j", "path": "big"}]), yes({"id": "$j"}, {"id": "$i"}),
    get(BIG, item="$j"), get(), say("complete", transfer_id="$t", items=[{"id": "$i", "status": "saved"}, {"id": "$j", "status": "saved"}]), DONE, both("saved", "saved"),
)  # fmt: skip

write("scenarios-v2.json", scenarios, "Conversations with a peer over /peerdrop/2. docs/protocol/conformance.md explains the steps. Made by scenarios_v2.py.")
