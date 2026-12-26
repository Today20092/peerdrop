"""Local role directory. No publication, implicit badge or inferred pair result."""

import argparse
import json
import re
from collections import Counter
from datetime import date
from pathlib import Path

import kit
from blake3 import blake3
from compatibility import BROWSER, OUT, REPORTS
from jsonschema import Draft202012Validator
from peerdrop_kit import matrix

ROLES = {name: role for name, (role, _) in REPORTS.items()} | dict.fromkeys(BROWSER, "browser-peer")
SCHEMA = Draft202012Validator(kit.REPORT)


def fingerprint(report):
    return blake3(json.dumps(report, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def assessment(report, current, review, today):
    """A local review covers exactly one report, including all of its manual checks."""
    if review and review.get("report_blake3") == fingerprint(report):
        if review.get("withdrawn") is True:
            return "withdrawn"
        try:
            if date.fromisoformat(review["expires"]) <= today:
                return "expired"
        except (ValueError, TypeError, KeyError):
            return "unknown"
    else:
        review = None
    checks = report["checks"]
    status = {c["test_id"]: c["status"] for c in checks}
    if "fail" in status.values() or report["verdict"] == "fail":
        return "failed"
    if report["verdict"] != "pass":
        return report["verdict"]
    if not report["peer"].get("commit") or "by_hand" not in report:
        return "unknown"
    if report["kit"]["contract_blake3"] != current:
        return "historical"
    role = report["role"]
    if len(status) != len(checks) or set(status) != {check.id for check in kit.selection(role, [])}:
        return "incomplete"
    announced = set(report["peer"]["capabilities"])
    judged = [matrix.judge(rule, role, announced, status) for rule in matrix.RULES]
    if judged != report["rules"] or matrix.verdict(judged, announced) != "pass":
        return "incomplete"
    manual = matrix.by_hand(judged, announced)
    if manual != report["by_hand"]:
        return "incomplete"
    if review and review.get("independent") is True and review.get("checked") == sorted(r["id"] for r in manual):
        return "verified-role"
    return "manual-pending" if manual else "automated-only"


def entry(name, report, current, review, today):
    unknown = {"name": name, "assessment": "unknown"}
    if not SCHEMA.is_valid(report) or report["role"] != ROLES[name]:
        return unknown
    counts = Counter(check["status"] for check in report["checks"])
    if counts != Counter(report["summary"]):
        return unknown
    peer, digest = report["peer"], report["kit"]["contract_blake3"]
    if name in BROWSER and name != "browser-" + peer["storage"]:
        return unknown
    return {
        "name": name,
        "role": report["role"],
        "storage": peer["storage"],
        "revision": peer.get("commit"),
        "version": peer["version"] if re.fullmatch(r"[0-9]+(?:\.[0-9]+){1,3}", peer["version"]) else None,
        "contract_blake3": digest,
        "current_contract": digest == current,
        "reported": report["verdict"],
        "summary": report["summary"],
        "manual_checks": len(report["by_hand"]) if "by_hand" in report and report["rules"] else None,
        "assessment": assessment(report, current, review, today),
    }


def directory(folder=OUT):
    current = kit.contract()
    roles = []
    for name in ROLES:
        try:
            report = json.loads((folder / f"{name}.json").read_text("utf-8"))
        except (OSError, ValueError):
            report = None
        roles.append(entry(name, report, current, None, date.today()))
    return {"version": 1, "profile": "peerdrop-profiles/1", "roles": roles, "pairs": [], "bridges": []}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reports", type=Path, default=OUT)
    print(json.dumps(directory(parser.parse_args().reports), indent=2))
