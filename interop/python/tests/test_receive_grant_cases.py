"""The cases of the design for receive grants agree with its rules (extensions/receive-grants.md), and
the Python peer decides each of them as they say, from a store on disk."""

import json
import os
import re
from pathlib import Path
from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator
from peerdrop_py.v2 import code, trust
from peerdrop_py.v2.offer import acceptable
from peerdrop_py.v2.receive import Serving

PAGE = Path(__file__).resolve().parents[3] / "docs/protocol/extensions/receive-grants.md"
RULES = PAGE.read_text("utf-8")
TABLE = json.loads(PAGE.with_suffix(".json").read_text("utf-8"))
CASES, FOLDERS = TABLE["cases"], TABLE["folders"]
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


PEER = "ab" * 32


class Played:
    """A case as the store of a receiver, on disk."""

    def __init__(self, tmp_path, monkeypatch, s):
        self.s, self.home, self.start = s, tmp_path / "state", s["now_ms"]
        self.inbox = tmp_path / "me" / "inbox"
        self.inbox.mkdir(parents=True)
        for name in "HOME", "USERPROFILE":
            monkeypatch.setenv(name, str(tmp_path / "me"))
        monkeypatch.setattr(trust, "_account_home", lambda: None)
        monkeypatch.setattr(trust, "_now", lambda: self.s["now_ms"])
        self.trust = trust.Trust(self.home)
        if "paired_ms" in s:
            record = {"peer": PEER, "label": "phone", "trust": "paired", "paired": s["paired_ms"] / 1000}
            self.trust._write(PEER, record | {"revoked": None, "addrs": []})
        self.grants = self.trust.grants
        kept = trust.Folder(self.inbox.resolve())
        kept.close()
        uses = [{"every": True} | use for use in s["uses"]]
        self.grants._write(f"uses-{PEER}", {"v": 1, "last_use_ms": s["last_use_ms"], "uses": uses})
        self.kept = kept.kept
        self.person(s)
        self.others = trust.Grants(self.home, self.trust)  # as another process
        for delivery in s["running"]:
            trust.Running(self.others, PEER, {}, trust.Folder(self.inbox.resolve()), self.asked(delivery, [], "nobody"))
        self.folder(s)
        if s["store"] == "failed":
            (self.grants.folder / f"uses-{PEER}.json").write_text("{", "utf-8")
        elif s["store"] in ("no_uses", "no_settings"):
            name = f"uses-{PEER}" if s["store"] == "no_uses" else "settings"
            (self.grants.folder / f"{name}.json").unlink()
        elif s["store"] == "no_lock":
            for module in trust, code:
                monkeypatch.setattr(module, "_try_lock", lambda fd: None)
                monkeypatch.setattr(module, "_unlock", lambda fd: None)  # Windows frees only what is locked

    def person(self, s):
        """What the person chose: the settings and the grant."""
        settings = {"v": 1, "paused": s["paused"], "must_stay_free": s["must_stay_free"]}
        self.grants._write("settings", settings)
        if "grant" in s:
            grant = s["grant"] | {"id": "g1", "folder": self.kept}
            grant["paired"] = grant.pop("paired_ms") / 1000
            self.grants._write(f"grant-{PEER}", grant)

    def folder(self, s):
        if s["folder"] == "missing":
            self.inbox.rmdir()
        elif s["folder"] in ("replaced", "link"):
            old = self.inbox.rename(self.inbox.parent / "old")
            if s["folder"] == "replaced":
                self.inbox.mkdir()
            else:
                try:
                    self.inbox.symlink_to(old, target_is_directory=True)
                except OSError:
                    pytest.skip("this account may not make links")
        elif s["folder"] == "refused":
            self.grants.states.append(self.inbox)

    def asked(self, delivery, items, by):
        s, here = self.s, {item["id"] for item in self.s["record"]["items"]}
        every = not here or here == {item["id"] for item in items}
        needed = sum(item.get("size", 0) for item in items)
        whole = all(acceptable(item, {"max_path_bytes": 4096}) for item in items)
        return trust.Asked(
            delivery, items, needed, whole, every, by, s["local_path"] == "now",
            lambda root: self.s.get("free_bytes", trust.UNKNOWN_ROOM), lambda drive: self.s["still_to_write"],
        )  # fmt: skip

    def used(self):
        uses = json.loads((self.grants.folder / f"uses-{PEER}.json").read_text("utf-8"))["uses"]
        recent = [use for use in uses if use["at_ms"] > self.start - trust.DAY]
        return len(recent), sum(use["bytes"] for use in recent)

    def decide(self, then=None):
        """What `Serving` and the store say: the result, the word for the person, and what it costs.
        `then`: what changes between the count and `accept` (G6)."""
        s, offer = self.s, self.s["offer"]
        serving = Serving.__new__(Serving)
        serving.peer, serving.paired = SimpleNamespace(receive_grants=s["on"]), self.trust.paired(PEER)
        serving.number = "1" if offer["by"] == "code" else None
        serving.into = self.inbox if offer["by"] == "fetch" else None
        if not serving._may_be_granted("t" if offer["by"] == "token" else None):
            return "without", None, None
        before = self.used() if s["store"] == "ok" else None
        said = self.grants.take(PEER, self.asked(offer["delivery"], offer["items"], s["record"]["by"]))
        if not isinstance(said, trust.Running):
            assert before is None or self.used() == before
            return ("ask", said, None) if said else ("without", None, None)
        assert before
        costs = dict(zip(("deliveries", "bytes"), (now - then for now, then in zip(self.used(), before))))
        if said.use and not said.use["every"]:
            costs["every"] = False
        why = None
        if then is not None:
            self.s = merge(s, then)
            assert then.keys() <= {"now_ms", "grant", "folder", "free_bytes", "still_to_write", "local_path"}
            self.person(self.s)
            try:
                self.folder(self.s)
            except PermissionError:
                assert os.name == "nt"
                said.release()
                pytest.skip("Windows lets nobody remove the folder that the peer holds open")
            why = self.grants.again(said, self.s["local_path"] == "now")
        said.release()
        assert self.used() == before  # no `accept` was sent
        return ("ask", why, None) if why else ("accept", None, costs)


# Version 1 and a holder have their own ways in, which never ask for a grant: test_v2_receive_grants.py
# plays both. "From anywhere" is a later slice.
ELSEWHERE = [c["name"] for c in CASES if c["change"].get("offer", {}).get("by") in ("v1", "holder")]
LATER = ["from anywhere, by choice"]
HERE = [case for case in CASES if case["name"] not in ELSEWHERE + LATER]


@pytest.mark.parametrize("case", HERE, ids=[case["name"] for case in HERE])
def test_case(tmp_path, monkeypatch, case):
    played = Played(tmp_path, monkeypatch, merge(TABLE["base"], case["change"]))
    try:
        assert played.decide(case.get("then")) == (case["result"], case.get("why"), case.get("costs"))
        if case.get("notes_end"):
            stored = played.grants._read(f"grant-{PEER}")
            assert stored and stored["ended"]
    finally:
        for run in list(played.others.own.values()):
            run.release()


@pytest.mark.parametrize("case", TABLE["acts"], ids=[case["name"] for case in TABLE["acts"]])
def test_act(tmp_path, monkeypatch, case):
    """What the person does, also when the settings are lost (G5)."""
    state = merge(TABLE["base"], {} if case["grants"] else {"grant": None})
    grants = Played(tmp_path, monkeypatch, state | {"paused": case["settings"] == "paused"}).grants
    file = grants.folder / "settings.json"
    if case["settings"] == "missing":
        file.unlink()
    elif case["settings"] == "failed":
        file.write_text("{", "utf-8")

    def stored():
        return {f.name: f.read_bytes() for f in grants.folder.glob("*.json")}

    before = stored()
    act = {
        "grant": lambda: grants.make(PEER, tmp_path / "me" / "inbox", "never"),
        "set": lambda: grants.set(must_stay_free=5),
        "revoke": lambda: grants.revoke(PEER),
        "pause": grants.pause,
        "turn_on": lambda: grants.pause(False, lost=True),
    }[case["act"]]
    if case["result"] == "unreadable":
        with pytest.raises(trust.SettingsLost):
            act()
        assert stored() == before
    else:
        act()
    try:
        after = "paused" if grants._settings()["paused"] else "on"
    except trust.UNREADABLE:
        after = "failed" if file.exists() else "missing"
    assert after == case["after"]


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


def test_refused_folders(tmp_path, monkeypatch):
    for name in [
        FOLDERS["home"],
        FOLDERS["state"],
        FOLDERS.get("account_home", "/"),
        *(case["folder"] for case in FOLDERS["cases"]),
    ]:
        if name != "/" and name not in FOLDERS["links"]:
            (tmp_path / name).mkdir(parents=True, exist_ok=True)
    for link, target in FOLDERS["links"].items():
        try:
            (tmp_path / link).symlink_to(tmp_path / target, target_is_directory=True)
        except OSError:
            pytest.skip("this account may not make links")
    home, state = tmp_path / FOLDERS["home"], tmp_path / FOLDERS["state"]
    for name in "HOME", "USERPROFILE":
        monkeypatch.setenv(name, str(home))
    account = FOLDERS.get("account_home")
    monkeypatch.setattr(trust, "_account_home", lambda: account and str(tmp_path / account))
    said = {case["folder"]: trust.refused((tmp_path / case["folder"]).resolve(), [state]) for case in FOLDERS["cases"]}
    assert said == {case["folder"]: case["refused"] for case in FOLDERS["cases"]}
