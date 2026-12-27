"""Hints for saved texts (§11.10). Running this file prints the generated examples for the JS study."""

import asyncio
import json
from pathlib import Path
from types import SimpleNamespace

import pytest
from peerdrop_py.rules import Malformed
from peerdrop_py.v2 import capability, frames, hello, messages, text_intent
from peerdrop_py.v2.receive import Serving

HINT = "x-text-intent"
ACTIONS = {"text": "show", "clipboard": "copy", "url": "open"}
LIMITS = hello.frame_limits(hello.OURS)
URL = b"https://example.invalid/notes"
BASE = {"id": "1", "kind": "file", "path": "message.txt", "mime": "text/plain"}


def propose(data, hint, local, remote):
    item = BASE | {"size": len(data)}
    if local and remote and text_intent.action(item | {HINT: hint}, data):
        item[HINT] = hint
    return item


def decide(item, data, negotiated=True, saved=True, gesture=None):
    """Given a valid core item, return a UI decision. Never perform it."""
    raw = item.get(HINT)
    if raw is not None and (not negotiated or item["kind"] != "file"):
        return "malformed"
    try:
        hint = None if raw is None else frames.code(ACTIONS, None)(raw)
    except Malformed:
        return "malformed"
    if not saved:
        return "stop"
    if hint is None or not text_intent.action(item, data):
        return "file"
    action = ACTIONS[hint]
    return ("allow-" if action == gesture else "offer-") + action


def examples():
    text = "Café ☕\n".encode()
    yield "ordinary file", text, {}, {}, "file"
    yield "URL in MIME alone", URL, {"mime": "text/uri-list"}, {"gesture": "open"}, "file"
    yield "inert", text, {HINT: "text"}, {}, "offer-show"
    yield "explicit show", text, {HINT: "text"}, {"gesture": "show"}, "allow-show"
    yield "no clipboard write", text, {HINT: "clipboard"}, {}, "offer-copy"
    yield "explicit copy", text, {HINT: "clipboard"}, {"gesture": "copy"}, "allow-copy"
    yield "no navigation", URL, {HINT: "url"}, {}, "offer-open"
    yield "wrong action", URL, {HINT: "url"}, {"gesture": "copy"}, "offer-open"
    yield "explicit open", URL, {HINT: "url"}, {"gesture": "open"}, "allow-open"
    yield "unverified", URL, {HINT: "url"}, {"saved": False, "gesture": "open"}, "stop"
    yield "omitted", text, {}, {"negotiated": False}, "file"
    yield "unsolicited", text, {HINT: "text"}, {"negotiated": False}, "malformed"
    yield "unknown", text, {HINT: "later"}, {}, "file"
    yield "null means absent", text, {HINT: None}, {}, "file"
    yield "bad code", text, {HINT: "OPEN!"}, {}, "malformed"
    yield "bad type", text, {HINT: ["open"]}, {}, "malformed"
    yield "other kind", b"", {"kind": "dir", HINT: "text"}, {}, "malformed"
    yield "wrong MIME", text, {"mime": "text/html", HINT: "text"}, {}, "file"
    yield "unknown size", text, {"size": None, HINT: "text"}, {}, "file"
    yield "size changed", text, {"size": len(text) - 1, HINT: "text"}, {}, "file"
    yield "maximum", b"x" * 65536, {HINT: "text"}, {}, "offer-show"
    for label, data in [("empty", b""), ("NUL", b"x\0y"), ("bad UTF-8", b"\xc0\x80"), ("too long", b"y" * 65537)]:
        yield label, data, {HINT: "clipboard"}, {"gesture": "copy"}, "file"
    for label, data in [
        ("scheme", b"file:///item"),
        ("authority", b"https://someone@example.invalid"),
        ("new line", URL + b"\n"),
        ("backslash", URL + b"\\next"),
        ("prefix", b"\xef\xbb\xbf" + URL),
        ("too long URL", URL.ljust(2049, b"x")),
    ]:
        yield label, data, {HINT: "url"}, {"gesture": "open"}, "file"


@pytest.mark.parametrize("local,remote", [(False, False), (False, True), (True, False), (True, True)])
@pytest.mark.parametrize("hint", ACTIONS)
def test_only_advertise_on_mutual_opt_in(local, remote, hint):
    item = propose(URL, hint, local, remote)
    assert (HINT in item) == (local and remote)
    frame = frames.encode({"type": "offer", "transfer_id": "t", "items": [item]}, LIMITS)
    assert messages.decode(frame[4:], LIMITS)["items"] == [item]


CASES = list(examples())
FIXTURE = json.loads((Path(__file__).parents[3] / "docs/protocol/fixtures/text-intent-v2.json").read_text("utf-8"))


@pytest.mark.parametrize("case", FIXTURE["texts"], ids=lambda c: c["name"])
def test_the_button_of_a_saved_text(case):
    data = bytes.fromhex(case["hex"]).ljust(case.get("fill_to", 0), b"x")
    assert text_intent.action(case["item"], data) == case["action"]


def test_items_with_a_hint():
    def parse(item):
        return messages.decode(json.dumps({"type": "offer", "transfer_id": "t", "items": [item]}).encode(), LIMITS)

    for case in FIXTURE["malformed_items"]:
        with pytest.raises(Malformed):
            parse(case["item"])
    for case in FIXTURE["well_formed_items"]:
        wanted = [HINT] if case["item"][HINT] is not None else []
        assert messages.needs(parse(case["item"])) == wanted, case["name"]


def test_a_hint_goes_only_where_both_peers_and_the_token_allow_it(tmp_path, monkeypatch):
    """Between two live peers. Without its hint a text is the same file: it never stops a transfer."""
    from peerdrop_py import rules
    from peerdrop_py.v2.send import push
    from test_v2_code import Meeting, on_the_lan

    seen, metadata = [], Serving._metadata

    def observe(serving, items, record):
        kept = metadata(serving, items, record)
        seen.append(([i.get(HINT) for i in items], [i.get(HINT) for i in kept]))
        return kept

    monkeypatch.setattr(Serving, "_metadata", observe)

    async def exchange():
        async with Meeting(tmp_path) as p:
            p.a.short_code = False

            async def sent(link, sender, receiver, text=URL.decode(), intent="url"):
                p.b.metadata, p.a.metadata = set(sender), set(receiver)
                out = await push(p.b, link, text=text, intent=intent)
                assert [i["status"] for i in out["items"]] == ["saved"]
                return seen.pop()

            def token(name, experiments):
                issued = p.a.issue("push", p.home / name, experiments=experiments)
                return rules.Link(issued.peer, "push", [], on_the_lan(p.a.endpoint), issued.token)

            assert await sent(p.link, {HINT}, set()) == ([None], [None])
            assert await sent(p.link, set(), {HINT}) == ([None], [None])
            assert await sent(p.link, {HINT}, {HINT}) == (["url"], ["url"])
            assert await sent(p.link, {HINT}, {HINT}, text="http://example.invalid") == ([None], [None])
            assert await sent(token("plain", ()), {HINT}, {HINT}) == (["url"], [None])
            assert await sent(token("granted", {HINT}), {HINT}, {HINT}) == (["url"], ["url"])
        assert (tmp_path / "granted").exists()

    asyncio.run(asyncio.wait_for(exchange(), timeout=60))


@pytest.mark.parametrize("negotiated,record,kept", [(False, None, False), (True, None, True), (True, {}, False)])
def test_the_receiver_drops_a_hint_that_is_not_allowed(negotiated, record, kept):
    serving = SimpleNamespace(
        negotiated=SimpleNamespace(has=lambda name: negotiated and name == capability.X_TEXT_INTENT)
    )
    item = BASE | {"size": 1, HINT: "text"}
    [got] = Serving._metadata(serving, [item], record)  # ty: ignore[invalid-argument-type]
    assert got == (item if kept else BASE | {"size": 1})


@pytest.mark.parametrize("name,data,fields,options,want", CASES, ids=[e[0] for e in CASES])
def test_decision(name, data, fields, options, want):
    assert decide(BASE | {"size": len(data)} | fields, data, **options) == want, name
    if want == "file" and set(fields) == {HINT} and isinstance(fields[HINT], str):
        assert HINT not in propose(data, fields[HINT], True, True)


@pytest.mark.parametrize("receiving", [True, False], ids=["rust-to-python", "python-to-rust"])
@pytest.mark.parametrize("approve", [True, False], ids=["save", "decline"])
@pytest.mark.parametrize("text", ["Café ☕\n", "https://example.invalid/å"], ids=["message", "url"])
def test_text_file_with_an_unextended_peer(tmp_path, built_cli, monkeypatch, receiving, approve, text):
    """Exercise real peers without adding an intent field or invoking an action."""
    import pair_matrix
    from peerdrop_py.v2 import capability
    from peerdrop_py.v2.session import Control

    source, inbox = tmp_path / "message.txt", tmp_path / "in"
    data = text.encode("utf-8")
    source.write_bytes(data)
    # The persistent Python sender needs multi_transfer. The receiver needs no capabilities.
    features = [] if receiving else ["multi_transfer"]
    monkeypatch.setattr(capability, "ours", lambda *args: features.copy())

    # The single-transfer receiver does not enter the persistent session callback.
    advertised, greeted = set(), Control.greeted

    def observe(control, agreed):
        advertised.add(tuple(agreed.ours["capabilities"]))
        greeted(control, agreed)

    monkeypatch.setattr(Control, "greeted", observe)

    async def decide():
        assert not (inbox / source.name).exists()
        return approve

    async def exchange():
        peer = await pair_matrix.Receiver.open(tmp_path / "python", receiving)
        try:
            args = built_cli, tmp_path, peer, source, inbox
            if receiving:
                outcome, _ = await pair_matrix.to_python(*args, decide=decide)
            else:
                outcome, _ = await pair_matrix.to_rust(*args, accept=approve)
            assert advertised == {tuple(features)}
            assert outcome == ("saved" if approve else "user_declined")
        finally:
            await peer.endpoint.close()

    asyncio.run(asyncio.wait_for(exchange(), timeout=30))
    files = {p.relative_to(inbox).as_posix(): p.read_bytes() for p in inbox.rglob("*") if p.is_file()}
    assert files == ({"message.txt": data} if approve else {})


if __name__ == "__main__":
    for name, data, fields, options, want in CASES:
        print(json.dumps([name, data.hex(), BASE | {"size": len(data)} | fields, options, want]))
