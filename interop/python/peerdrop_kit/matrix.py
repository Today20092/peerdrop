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


NEEDS = {r["id"]: r.get("capability") for r in RULES}


def _binds(rule, announced) -> bool:
    """What a peer announces binds it, whatever its role."""
    level = rule["level"]
    return level == "mandatory" or level == "optional" and NEEDS[rule["id"]] in announced


def verdict(rules, announced) -> str:
    """`pass` only if every rule that binds this peer was shown to hold, but for those that only a
    person can check: `by_hand` names them."""
    if any(r["status"] == "fail" for r in rules):
        return "fail"
    open_ = any(_binds(r, announced) and r["status"] == "unsupported" for r in rules)
    return "incomplete" if open_ else "pass"


def by_hand(rules, announced) -> list:
    """The rules that bind this peer and that a person still has to check, with how."""
    return [
        {"id": r["id"], "spec_section": r["spec_section"], "how": r["by_hand"]}
        for r in rules
        if "by_hand" in r and r["status"] != "fail" and _binds(r, announced)
    ]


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
