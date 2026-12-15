"""Compares the kit's reports of the base revision with those of a change, rule by rule and role by role.

    python interop/python/compare.py BASE_FOLDER HEAD_FOLDER --evidence FILE --summary FILE

Each folder holds reports as compatibility.py --out writes them. The evidence is JSON, the summary
Markdown for a person. Exit codes: 0 nothing got worse, 1 an alert, 2 the comparison could not run.
"""

import argparse
import json
import sys
from pathlib import Path


def load(folder) -> dict:
    """The reports of a folder by (name, role)."""
    out = {}
    for file in sorted(Path(folder).glob("*.json")):
        r = json.loads(file.read_text("utf-8"))
        out[file.stem, r["role"]] = r
    return out


def worse(b, h) -> bool:
    """A pass that is no longer one, or a failure that is new. Nothing else counts as a pass."""
    return b == "pass" and h != "pass" or h == "fail" and b != "fail"


def compare(base, head) -> dict:
    alerts, missing, reports = [], [], []
    for key in sorted(base.keys() | head.keys()):
        name, role = key
        if key not in head:
            missing.append({"report": name, "role": role, "in": "head"})
            alerts.append({"report": name, "role": role, "missing": "head"})
            continue
        if key not in base:
            missing.append({"report": name, "role": role, "in": "base"})
        was, now = base.get(key, {"checks": [], "rules": []}), head[key]
        entry = {"report": name, "role": role, "base": about(base.get(key)), "head": about(now)}
        for kind, field, id_of in (("rule", "rules", "id"), ("check", "checks", "test_id")):
            before = {x[id_of]: x["status"] for x in was[field]}
            after = {x[id_of]: x["status"] for x in now[field]}
            entry[f"changed_{field}"] = changed = []
            for id in sorted(before.keys() | after.keys()):
                b, h = before.get(id, "missing"), after.get(id, "missing")
                if b != h:
                    changed.append({kind: id, "base": b, "head": h})
                if worse(b, h):
                    alerts.append({"report": name, "role": role, kind: id, "base": b, "head": h})
        reports.append(entry)
    return {"evidence_version": 1, "alert": bool(alerts), "alerts": alerts, "missing": missing, "reports": reports}


def about(report):
    """What a report is about. Nothing else of it leaves: no adapter, no reason, no environment."""
    if report:
        return {"commit": report["peer"].get("commit", ""), "contract_blake3": report["kit"]["contract_blake3"], "verdict": report["verdict"]}


def side(s) -> str:
    return f"`{s['commit'][:12]}` `{s['contract_blake3'][:12]}` {s['verdict']}" if s else "none"


def summary(evidence) -> str:
    out = ["## Compatibility against the base revision", ""]
    out.append("**Alert: something got worse.**" if evidence["alert"] else "Nothing got worse.")
    out.append("A pass is only a pass: a check that is skipped, unsupported, missing or left to a person is not one.")
    out += ["", "| Report | Role | Base: commit, contract, verdict | Change: commit, contract, verdict |", "| --- | --- | --- | --- |"]
    out += [f"| `{r['report']}` | `{r['role']}` | {side(r['base'])} | {side(r['head'])} |" for r in evidence["reports"]]
    if evidence["alerts"]:
        out += ["", "### Alerts", ""]
    for a in evidence["alerts"]:
        what = f"the whole report is missing in {a['missing']}" if "missing" in a else f"`{a.get('rule') or a['check']}` {a['base']} → {a['head']}"
        out.append(f"- `{a['report']}` ({a['role']}): {what}")
    if evidence["missing"]:
        out += ["", "### Missing reports", ""]
        out += [f"- `{m['report']}` ({m['role']}): none in {m['in']}" for m in evidence["missing"]]
    for kind, field in (("rule", "changed_rules"), ("check", "changed_checks")):
        rows = [f"| `{r['report']}` | `{c[kind]}` | {c['base']} | {c['head']} |" for r in evidence["reports"] for c in r[field]]
        if rows:
            out += ["", f"### Changed {kind}s", "", f"| Report | {kind.title()} | Base | Change |", "| --- | --- | --- | --- |", *rows]
    return "\n".join(out) + "\n"


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("base", type=Path)
    parser.add_argument("head", type=Path)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--summary", type=Path, required=True)
    args = parser.parse_args(argv)
    evidence = compare(load(args.base), load(args.head))
    args.evidence.write_text(json.dumps(evidence, indent=1) + "\n", "utf-8")
    args.summary.write_text(summary(evidence), "utf-8")
    return 1 if evidence["alert"] else 0


if __name__ == "__main__":
    sys.exit(main())
