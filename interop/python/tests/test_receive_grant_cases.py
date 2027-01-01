"""The cases of the design for receive grants agree with its rules (extensions/receive-grants.md). The
Python peer has no grant yet: `decide` and `refused` only read the page, and go once it runs the
same cases."""

import json
import os
import re
import sys
from pathlib import Path

import pytest
from jsonschema import Draft202012Validator

PAGE = Path(__file__).resolve().parents[3] / "docs/protocol/extensions/receive-grants.md"
RULES = PAGE.read_text("utf-8")
TABLE = json.loads(PAGE.with_suffix(".json").read_text("utf-8"))
CASES, FOLDERS = TABLE["cases"], TABLE["folders"]
DAY = 24 * 60 * 60 * 1000
FIELDS = TABLE["base"]["grant"].keys()
WORDS = re.findall(r"^\| `(\w+)` \|", RULES.split("### G3.")[1].split("### G4.")[0], re.MULTILINE)


def merge(base, change):
    """RFC 7396."""
    if not isinstance(change, dict):
        return change
    out = dict(base) if isinstance(base, dict) else {}
    for key, value in change.items():
        if value is None:
            out.pop(key, None)
        else:
            out[key] = merge(out.get(key), value)
    return out


def same(item, known):
    fixed = all(item.get(k) == known.get(k) for k in ("id", "kind", "path", "size", "modified_ms"))
    return fixed and ("blake3" not in item or "blake3" not in known or item["blake3"] == known["blake3"])


def plain(item):
    fine = item["kind"] == "file" and "size" in item and ".." not in item["path"].split("/")
    return fine and not any(key.startswith("x-") for key in item)


def decide(s, counted_ms=None):
    """What G2 to G4 say: the result, the word for the person, and what it costs. `counted_ms`: it was
    counted then, and this is the look just before `accept` (G6)."""
    grant, offer, items = s.get("grant"), s["offer"], s["offer"]["items"]
    if not s["on"] or not grant or "paired_ms" not in s or offer["by"] != "pairing":
        return "without", None, None
    known = grant.keys() == FIELDS and grant["v"] == 1 and grant["routes"] in ("local", "anywhere")
    if s["store"] != "ok" or not known:
        return "ask", "unreadable", None
    now, record = s["now_ms"], s["record"]
    uses = [use for use in s["uses"] if use["at_ms"] > (counted_ms or now) - DAY]
    free = record["by"] == "grant" and any(
        use["delivery"] == offer["delivery"] and use.get("every", True) for use in uses
    )
    free = free and all(any(same(item, kept) for kept in record["items"]) for item in items)
    size = sum(item.get("size", 0) for item in items)
    deliveries, cost = (0, 0) if free else (1, size)
    running = s["running"]
    rows = {
        "paused": s["paused"],
        "revoked": grant["revoked"],
        "pairing_ended": grant["paired_ms"] != s["paired_ms"],
        "ended": grant["ended"] or grant["ends"] != "never" and grant["ends"] <= now,
        "clock": now < max(grant["made_ms"], s["last_use_ms"]),
        "asked_before": record["by"] == "person",
        "content": not all(map(plain, items)),
        "files": len(items) > grant["files"],
        "file_size": any(item.get("size", 0) > grant["file_size"] for item in items),
        "daily_deliveries": len(uses) + deliveries > grant["daily_deliveries"] and not free,
        "daily_bytes": sum(use["bytes"] for use in uses) + cost > grant["daily_bytes"] and not free,
        "at_once": len(running) >= grant["at_once"] or offer["delivery"] in running,
        "folder": s["folder"] != "same",
        "free_space": s.get("free_bytes", 0) - s["still_to_write"] - size < s["must_stay_free"],
        "not_local": grant["routes"] == "local" and s["local_path"] != "now",
    }
    why = next((word for word in WORDS if rows.get(word)), None)
    costs = {"deliveries": deliveries, "bytes": cost}
    if not free and len(items) < len(record["items"]):
        costs["every"] = False
    return ("ask", why, None) if why else ("accept", None, costs)


@pytest.mark.parametrize("case", CASES, ids=[case["name"] for case in CASES])
def test_case(case):
    expected = case["result"], case.get("why"), case.get("costs")
    state = merge(TABLE["base"], case["change"])
    counted_ms = None
    if "then" in case:
        assert decide(state)[0] == "accept"
        counted_ms = state["now_ms"]
        state = merge(state, case["then"])
    assert decide(state, counted_ms) == expected
    ends = state.get("grant", {}).get("ends", "never")
    passed = ends != "never" and ends <= state["now_ms"]
    assert case.get("notes_end", False) == (passed and case.get("why") not in ("ended", "unreadable"))


@pytest.mark.parametrize("case", TABLE["acts"], ids=[case["name"] for case in TABLE["acts"]])
def test_act(case):
    """What G5 says of settings that are lost."""
    lost = case["grants"] > 0 and case["settings"] in ("missing", "failed")
    act, kept = case["act"], case["settings"]
    if act in ("pause", "turn_on"):
        expected = "done", "paused" if act == "pause" else "on"
    elif act == "revoke":
        expected = "done", kept
    else:
        expected = ("unreadable", kept) if lost else ("done", "on" if kept == "missing" else kept)
    assert (case["result"], case["after"]) == expected


def test_every_reason_has_a_case_and_the_page_names_it():
    assert set(WORDS) == {case["why"] for case in CASES if case["result"] == "ask"}
    assert all(f"### {case['rule']}. " in RULES for case in CASES)
    names = [case["name"] for case in CASES]
    assert len(names) == len(set(names))


def test_a_peer_can_be_sent_every_item():
    core, *more = (
        json.loads((PAGE.parents[1] / f"schema/{name}.schema.json").read_text("utf-8"))
        for name in ("peerdrop-v2", "x-metadata", "x-text-intent")
    )
    item = {"$defs": core["$defs"], "allOf": [{"$ref": "#/$defs/offer_item"}, *more]}
    for case in CASES:
        state = merge(TABLE["base"], case["change"])
        for sent in state["offer"]["items"] + state["record"]["items"]:
            Draft202012Validator(item).validate(sent)


def refused(folder: Path, homes: list[Path], state: Path) -> bool:
    """What G7 says, by the identity of the folders."""

    def above(low: Path, high: Path):
        """Whether `high` is `low` or one of its parents."""
        return any(os.path.samefile(at, high) for at in (low, *low.parents))

    folder, state = folder.resolve(), state.resolve()
    if folder == folder.parent or folder.stat().st_dev != folder.parent.stat().st_dev:
        return True
    if above(state, folder) or above(folder, state):
        return True
    system = {"darwin": "library", "win32": "appdata"}.get(sys.platform)
    for home in (home.resolve() for home in homes):
        below = folder.relative_to(home).parts if above(folder, home) else ()
        settings = any(name.startswith(".") for name in below) or [name.lower() for name in below[:1]] == [system]
        if above(home, folder) or settings:
            return True
    return False


def test_refused_folders(tmp_path):
    for name in [
        FOLDERS["home"],
        FOLDERS["account_home"],
        FOLDERS["state"],
        *(case["folder"] for case in FOLDERS["cases"]),
    ]:
        if name != "/" and name not in FOLDERS["links"]:
            (tmp_path / name).mkdir(parents=True, exist_ok=True)
    for link, target in FOLDERS["links"].items():
        try:
            (tmp_path / link).symlink_to(tmp_path / target, target_is_directory=True)
        except OSError:
            pytest.skip("this account may not make links")
    homes, state = [tmp_path / FOLDERS[key] for key in ("home", "account_home")], tmp_path / FOLDERS["state"]
    said = {case["folder"]: refused(tmp_path / case["folder"], homes, state) for case in FOLDERS["cases"]}
    assert said == {case["folder"]: case["refused"] for case in FOLDERS["cases"]}
