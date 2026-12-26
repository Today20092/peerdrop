"""Local role directory. No publication, implicit badge or inferred pair result."""

import argparse
import json
import re
from collections import Counter
from datetime import date, datetime
from pathlib import Path

import kit
from blake3 import blake3
from compatibility import BROWSER, OUT, REPORTS
from jsonschema import Draft202012Validator
from peerdrop_kit import matrix

ROLES = {name: role for name, (role, _) in REPORTS.items()} | dict.fromkeys(BROWSER, "browser-peer")
PROGRAMS = {
    "peerdrop-py": "peerdrop_py",
    "peerdrop-cli": "peerdrop",
    "clean-room-sender": "peerdrop-lite",
    "clean-room-receiver": "peerdrop-lite",
    **dict.fromkeys(BROWSER, "peerdrop-web"),
}
SCHEMA = Draft202012Validator(kit.REPORT)


def fingerprint(report):
    return blake3(json.dumps(report, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def assessment(report, current, review, today):
    """A local review covers exactly one report, including all of its manual checks."""
    if isinstance(review, dict) and review.get("report_blake3") == fingerprint(report):
        if review.get("withdrawn") is True:
            return "withdrawn"
        if review.get("withdrawn", False) is not False:
            return "unknown"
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
    if report["kit"] != {"version": kit.VERSION, "matrix": matrix.MATRIX["version"], "contract_blake3": current}:
        return "historical"
    role = report["role"]
    sections = {c.id: c.section for c in kit.selection(role, [])}
    if len(status) != len(checks) or {c["test_id"]: c["spec_section"] for c in checks} != sections:
        return "incomplete"
    if report["recovery"] != kit.recovery(status):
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
    if name not in ROLES or not SCHEMA.is_valid(report) or report["role"] != ROLES[name]:
        return unknown
    counts = Counter(check["status"] for check in report["checks"])
    if counts != Counter(report["summary"]):
        return unknown
    peer, digest = report["peer"], report["kit"]["contract_blake3"]
    storage = name.removeprefix("browser-") if name in BROWSER else "durable"
    if peer["name"] != PROGRAMS[name] or peer["storage"] != storage:
        return unknown
    if not re.fullmatch(r"[0-9]+(?:\.[0-9]+){1,2}", peer["version"]):
        return unknown
    try:
        tested = datetime.strptime(report["environment"]["started"], "%Y-%m-%dT%H:%M:%SZ").date()
    except ValueError:
        return unknown
    by_hand = report.get("by_hand") if report["rules"] else None
    return {
        "name": name,
        "role": report["role"],
        "storage": peer["storage"],
        "revision": peer.get("commit"),
        "version": peer["version"],
        "tested": tested.isoformat(),
        "contract_blake3": digest,
        "current_contract": digest == current,
        "reported": report["verdict"],
        "summary": report["summary"],
        "manual_checks": len(by_hand) if by_hand is not None else None,
        "manual_rules": [c["id"] for c in by_hand if c["id"] in matrix.NEEDS] if by_hand is not None else None,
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


def table(data):
    """Public fields only. The full hashes and manual rule IDs remain available in JSON."""
    yield "| Program | Version | Role | Storage | Tested | Revision | Contract | Reported | Manual | Assessment |"
    yield "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |"
    keys = (
        "name",
        "version",
        "role",
        "storage",
        "tested",
        "revision",
        "contract_blake3",
        "reported",
        "manual_checks",
        "assessment",
    )
    for row in data["roles"]:
        cells = []
        for key in keys:
            value = row.get(key)
            if value and key in {"revision", "contract_blake3"}:
                value = value[:12]
            cells.append("unknown" if value is None else str(value))
        yield "| " + " | ".join(cells) + " |"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reports", type=Path, default=OUT)
    parser.add_argument("--table", action="store_true", help="write a Markdown table instead of JSON")
    args = parser.parse_args()
    data = directory(args.reports)
    print("\n".join(table(data)) if args.table else json.dumps(data, indent=2))
