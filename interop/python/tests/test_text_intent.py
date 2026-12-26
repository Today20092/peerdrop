"""Draft x-text-intent. Running this file emits only generated examples for the JS study."""

import json
import re

import pytest
from peerdrop_py.rules import Malformed
from peerdrop_py.v2 import frames, hello, messages

HINT = "x-text-intent"
ACTIONS = {"text": "show", "clipboard": "copy", "url": "open"}
LIMITS = hello.frame_limits(hello.OURS)
URL = b"https://example.invalid/notes"
BASE = {"id": "1", "kind": "file", "path": "message.txt", "mime": "text/plain"}


def valid(data, hint):
    if not 1 <= len(data) <= 65536 or b"\0" in data:
        return False
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        return False
    if hint != "url":
        return True
    return len(data) <= 2048 and bool(
        re.fullmatch(r"https://(?:[a-z][a-z0-9]{0,62}\.)+[a-z]{2,63}(?:/[a-zA-Z0-9/_-]*)?", text)
    )


def propose(data, hint, local, remote):
    item = BASE | {"size": len(data)}
    if local and remote and hint in ACTIONS and valid(data, hint):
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
    if hint is None or item.get("mime") != "text/plain" or item.get("size") != len(data) or not valid(data, hint):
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
    # A real unextended v2 decoder must preserve the ordinary file.
    assert messages.decode(frame[4:], LIMITS)["items"] == [BASE | {"size": len(URL)}]


CASES = list(examples())


@pytest.mark.parametrize("name,data,fields,options,want", CASES, ids=[e[0] for e in CASES])
def test_decision(name, data, fields, options, want):
    assert decide(BASE | {"size": len(data)} | fields, data, **options) == want, name
    if want == "file" and set(fields) == {HINT} and isinstance(fields[HINT], str):
        assert HINT not in propose(data, fields[HINT], True, True)


if __name__ == "__main__":
    for name, data, fields, options, want in CASES:
        print(json.dumps([name, data.hex(), BASE | {"size": len(data)} | fields, options, want]))
