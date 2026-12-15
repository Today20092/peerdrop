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
    alerts = []
    for key in base.keys() | head.keys():
        name, role = key
        was, now = base.get(key, {"checks": [], "rules": []}), head.get(key, {"checks": [], "rules": []})
        for kind, field, id_of in (("rule", "rules", "id"), ("check", "checks", "test_id")):
            before = {x[id_of]: x["status"] for x in was[field]}
            after = {x[id_of]: x["status"] for x in now[field]}
            for id in sorted(before.keys() | after.keys()):
                b, h = before.get(id, "missing"), after.get(id, "missing")
                if worse(b, h):
                    alerts.append({"report": name, "role": role, kind: id, "base": b, "head": h})
    return {"evidence_version": 1, "alert": bool(alerts), "alerts": alerts}


def summary(evidence) -> str:
    out = ["## Compatibility against the base revision", ""]
    out += [f"- `{a['report']}` ({a['role']}): `{a.get('rule') or a['check']}` {a['base']} → {a['head']}" for a in evidence["alerts"]]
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
