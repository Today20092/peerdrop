"""The rules, what each is for a role, and what the results of its checks make of it."""

import json
from fnmatch import fnmatchcase

from .checks import ALL
from .script import FOLDER

FILE = FOLDER / "../conformance/rules-v2.json"
TABLE = FOLDER / "../conformance/rules-v2.md"
MATRIX = json.loads(FILE.read_text("utf-8"))
ROLES, RULES = MATRIX["roles"], MATRIX["rules"]


def proves(rule, check) -> bool:
    return any(fnmatchcase(check.id, pattern) for pattern in rule["checks"])


def checks_of(rule, role) -> list:
    """The checks that show whether a peer of this role keeps this rule."""
    if rule["levels"][role] == "inapplicable":
        return []
    sides = [*ROLES[role]["sides"], None]
    return [c for c in ALL if c.side in sides and proves(rule, c)]


def judge(rule, role, announced, results) -> dict:
    """What became of one rule. `results`: the status of each check by id."""
    level, capability = rule["levels"][role], rule.get("capability")
    out = {"id": rule["id"], "spec_section": rule["section"], "level": level}
    if level == "inapplicable":
        return {**out, "status": "inapplicable"}
    found = {results[c.id] for c in checks_of(rule, role)}
    if "fail" in found:
        return {**out, "status": "fail"}
    if capability and capability not in announced:
        return {**out, "status": "unsupported", "reason": f"the peer does not announce {capability}"}
    if "later" in rule:
        return {**out, "status": "unsupported", "reason": f"the kit cannot check this yet: {rule['later']}"}
    if "unsupported" in found:
        return {**out, "status": "unsupported", "reason": "see its checks"}
    if "by_hand" in rule:
        out["by_hand"] = rule["by_hand"]
    return {**out, "status": "pass" if found else "by_hand"}


def verdict(rules, announced) -> str:
    """`pass` only if every rule that binds this peer was shown to hold, but for those that only a
    person can check. What a peer announces binds it, whatever its role."""
    if any(r["status"] == "fail" for r in rules):
        return "fail"
    needs = {r["id"]: r.get("capability") for r in RULES}

    def binds(r):
        return r["level"] == "mandatory" or r["level"] == "optional" and needs[r["id"]] in announced

    return "incomplete" if any(binds(r) and r["status"] == "unsupported" for r in rules) else "pass"


def table() -> str:
    """The rules as Markdown."""
    short = {"mandatory": "**must**", "optional": "may", "inapplicable": "–"}
    out = [
        f"# The rules of PeerDrop v2 by role, version {MATRIX['version']}", "",
        "Made from [`rules-v2.json`](rules-v2.json) by `kit.py --write-docs`. "
        "[The guide](../conformance.md#check-a-version-2-peer) says how to read it.", "",
        f"| Rule | § | What it says | {' | '.join(ROLES)} | Shown by |",
        "| --- | --- | --- |" + " --- |" * (len(ROLES) + 1),
    ]  # fmt: skip
    for rule in RULES:
        levels = " | ".join(short[rule["levels"][role]] for role in ROLES)
        shown = [f"`{c}`" for c in rule["checks"]]
        shown += [f"By hand: {rule['by_hand']}"] if "by_hand" in rule else []
        shown += [f"Not yet: {rule['later']}"] if "later" in rule else []
        needs = f". Needs `{rule['capability']}`" if "capability" in rule else ""
        out.append(
            f"| `{rule['id']}` | {rule['section'][1:]} | {rule['rule']}{needs} | {levels} | {', '.join(shown)} |"
        )
    return "\n".join(out) + "\n"
