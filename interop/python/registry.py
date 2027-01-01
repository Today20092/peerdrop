"""Generate a searchable directory from the reports. Each result is scoped to one build."""

import argparse
import json
import re
import tomllib
from collections import Counter
from datetime import UTC, date, datetime
from itertools import permutations
from pathlib import Path

import kit
import pair_matrix
from pair_matrix import fingerprint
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


PROFILES = json.loads(matrix.FILE.with_name("profiles.json").read_text("utf-8"))
TARGETS = json.loads((OUT / "bridges/targets.json").read_text("utf-8"))["targets"]
PAIR_REPORTS = (
    "../../audits/2026-12-26-pair.json",
    "../../audits/2026-12-26-pair-windows.json",
    "pairs/2026-12-27-v0.1.0-windows.json",
    "pairs/2026-12-27-windows.json",
)
LOCAL_PROGRAM_REPORTS = ("trials/local-programs-2027-01-01.json",)
LOCAL_PROGRAM_STATUSES = ("pass", "unsupported", "skipped", "fail")
LOCAL_PROGRAM_OUTCOMES = (
    "saved",
    "received",
    "acknowledged",
    "arrived",
    "declined",
    "cancelled",
    "unconfirmed",
    "failed",
    "refused_before_offer",
    "unsupported_platform",
    "awaiting_owner_stability_decision",
    "external_binaries_not_run_here",
)
ROOT = Path(__file__).resolve().parents[2]
APP_INTERFACE = json.loads((ROOT / "docs/bindings/application-v1.json").read_text("utf-8"))
# What the tests of each program did not show. The reports say what they did.
LIMITS = {
    "peerdrop-py": "Reference peer. Asks for ranges only up to 4 MiB",
    "peerdrop-cli": "No role report from macOS",
    "clean-room-sender": "Failed checks. A trial, not for use",
    "clean-room-receiver": "Failed checks. A trial, not for use",
    "browser-durable": "Needs a relay. Private browser storage, which the browser may delete",
    "browser-handed_off": "Needs a relay. A download cannot confirm a final save",
}
# Versions come from the manifests. Package availability is in docs/bindings/packages.md.
LIBRARIES: dict[str, dict] = {
    "peerdrop (Rust crate)": {
        "language": "Rust",
        "manifest": "crates/peerdrop/Cargo.toml",
        "platforms": ["Linux", "Windows", "macOS"],
        "published": True,
        "sides": ["initiator", "acceptor"],
        "storage": "durable, or what the app's own destination says",
        "limits": "Mobile apps need their own binding",
        "example": "../../../crates/peerdrop/examples/swap.rs",
    },
    "peerdrop-web (WebAssembly)": {
        "language": "JavaScript",
        "manifest": "crates/peerdrop-web/Cargo.toml",
        "platforms": ["Chromium"],
        "sides": ["initiator", "acceptor"],
        "storage": "durable or handed_off",
        "limits": "Needs a relay. Firefox was sampled. Safari is untested",
        "example": "../../../interop/web/README.md",
    },
    "peerdrop-py (Python wheel)": {
        "language": "Python",
        "manifest": "interop/python/pyproject.toml",
        "platforms": ["Linux", "Windows", "macOS"],
        "sides": ["initiator", "acceptor"],
        "storage": "durable",
        "limits": "Reference peer, no stable API",
        "example": "../../../interop/python/examples/packed_pair.py",
    },
    "peerdrop-local (Node.js and Bun)": {
        "language": "TypeScript",
        "manifest": "crates/peerdrop-cli/Cargo.toml",
        "platforms": ["Linux", "Windows", "macOS"],
        "sides": ["initiator"],
        "storage": "durable",
        "limits": "Starts the installed command. Sends, fetches and checks, no inbox",
        "example": "../../../interop/node/swap.mjs",
    },
}
# Each: its limit, and the stable capability that it cannot do without.
EXPERIMENTS = {
    "x-short-code": ("security review pending", None),
    "x-pake-pair": ("security review pending", None),
    "x-exec-mode": ("Unix only", None),
    "x-symlink": ("Unix only", None),
    "x-preview": ("pictures up to 40 KiB", "fetch"),
    "x-compress-zstd": ("requires zstd", None),
    "x-relay-list": ("security review pending", None),
    "x-rendezvous": ("no client in the command, security review pending", None),
    "x-peerdrop-hold": ("through encrypted hand-off, pickup pending, security review pending", None),
    "x-small-batch": ("field measurements pending", None),
    "x-text-intent": ("a hint for apps, no switch in the command", None),
    "x-content-reuse": ("draft", "bao_ranges"),
    "x-striped": ("draft", None),
    "x-webrtc": ("draft", None),
}


def review_status(report, review, today):
    """Withdrawal takes priority. Only a matching independent record can credit a run."""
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
        if review.get("independent") is True:
            return "independent"
    return None


def assessment(report, current, review, today):
    decision = review_status(report, review, today)
    if decision and decision != "independent":
        return decision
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
    if decision == "independent" and review.get("checked") == sorted(r["id"] for r in manual):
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
    if tested > today:
        return unknown
    system = report["environment"]["system"]
    experiments = peer.get("experiments", [])
    if not isinstance(experiments, list) or not all(isinstance(e, str) for e in experiments):
        return unknown
    by_hand = report.get("by_hand") if report["rules"] else None
    return {
        "name": name,
        "program": PROGRAMS[name],
        "maintainer": None if name.startswith("clean-room") else "Today20092/peerdrop",
        "binding": "iroh",
        "role": report["role"],
        "sides": matrix.ROLES[report["role"]]["sides"],
        "platform": system if system in ("Linux", "Windows", "Darwin", "FreeBSD") else None,
        "license": "MIT OR Apache-2.0",
        "limits": LIMITS[name],
        "report": f"{name}.json",
        "report_blake3": fingerprint(report),
        "kit": report["kit"]["version"] if re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", report["kit"]["version"]) else None,
        "capabilities": sorted(set(peer["capabilities"]).intersection(PROFILES["features"])),
        "experiments": sorted(set(experiments).intersection(EXPERIMENTS)),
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


def pair_entry(report, current, review, today, source=None):
    row = {"name": "peerdrop-cli + peerdrop-py", "report": source, "assessment": "unknown"}
    if not pair_matrix.context_valid(report) or report.get("verdict") not in ("pass", "partial", "fail"):
        return row
    if report["version"] == 2 and date.fromisoformat(report["tested"]) > today:
        return row
    observed = pair_matrix.observations(report)
    jobs = pair_matrix.DIRECTIONS if report["version"] == 1 else pair_matrix.JOBS
    decision = review_status(report, review, today)
    if decision and decision != "independent":
        status = decision
    elif report["verdict"] == "fail" or any(c["status"] in ("fail", "error", "timeout") for c in observed.values()):
        status = "failed"
    elif report["verdict"] == "partial":
        status = "partial"
    elif not pair_matrix.complete(report, report["contract_blake3"]):
        status = "incomplete"
    elif report["version"] == 1 or report["contract_blake3"] != current or not pair_matrix.current_scope(report):
        status = "historical"
    elif (
        decision == "independent"
        and review.get("checked") == sorted(jobs)
        and all(report["builds"][name]["revision"] for name in ("python", "rust"))
    ):
        status = "reproduced-pair"
    else:
        status = "self-reported"
    keys = ("blake3", "revision", "version") if report["version"] == 2 else ("blake3", "revision")
    builds = {name: {key: report["builds"][name][key] for key in keys} for name in ("python", "rust")}
    return row | {
        "report_blake3": fingerprint(report),
        "version": report["version"],
        "builds": builds,
        "tested": report["tested"] if report["version"] == 2 else None,
        "platform": report["os"],
        "kit": report["kit"],
        "contract_blake3": report["contract_blake3"],
        "binding": report["binding"],
        "network": report["network"],
        "storage": report["storage"],
        "reported": report["verdict"],
        "outside_focus": report.get("outside_focus") if report["version"] == 2 else None,
        "assessment": status,
        "cells": [
            pair_matrix.identity(job, report["version"]) | observed.get(job, {"status": "missing"}) for job in jobs
        ],
    }


def window_cases(versions):
    """The only cases a window report can hold, as they read when they go right. True marks a required one."""

    def case(name, kind, direction, first, second, status, outcome, **other):
        return {
            "id": name,
            "case": kind,
            "direction": direction,
            "from_program": versions[first],
            "to_program": versions[second],
            "app_interface": "peerdrop-app/1",
            "adapter_version": None,
            "wire": "/peerdrop/2",
            "status": status,
            "outcome": outcome,
            "prompts": int(status == "pass"),
            "checked": kind == "lose",
        } | other

    refused = ("unsupported", "refused_before_offer")
    for slot in versions:
        for kind, outcome in (("accept", "saved"), ("decline", "declined"), ("cancel", "cancelled")):
            yield True, case(f"{slot}-{kind}", kind, f"{slot}-to-{slot}", slot, slot, "pass", outcome)
    for first, second in permutations(versions, 2):
        way = f"{first}-to-{second}"
        yield True, case(way + "-lose", "lose", way, first, second, "pass", "saved")
    for slot in ("oldest", "previous"):
        name, kind = f"newer-app-on-{slot}", "newer-app-unsupported-op"
        yield True, case(name, kind, f"newer-app-to-{slot}", slot, slot, *refused)
    for name, kind, interface in (
        ("incompatible-app-major", "incompatible-major", "peerdrop-app/2"),
        ("incompatible-cli-v", "incompatible-cli-v", "peerdrop-app/1"),
    ):
        yield True, case(name, kind, f"{kind}-to-current", "current", "current", *refused, app_interface=interface)
    yield (
        False,
        case(
            "posix-fd-passing-windows-and-browsers",
            "platform-binding",
            "host-to-helper",
            "current",
            "current",
            "unsupported",
            "unsupported_platform",
            adapter_version="trial-1",
            wire=None,
        ),
    )
    skipped = ("oldest", "current", "skipped")
    yield (
        False,
        case(
            "stable-app-major",
            "stable-major-window",
            "host-to-program",
            *skipped,
            "awaiting_owner_stability_decision",
        ),
    )
    for helper, outcome in (("localsend", "acknowledged"), ("sendme", "received")):
        for first, second in permutations(versions, 2):
            way = f"{first}-to-{second}"
            name, adapter = f"installed-{helper}-{way}", "trial-1->trial-2"
            yield (
                False,
                case(name, "installed-helper", way, first, second, "pass", outcome, adapter_version=adapter),
            )


def window_case(item, expected):
    """The case as planned, or its own failed or skipped result. None if it is neither."""
    if item == expected:
        return expected
    result = {key: item.get(key) for key in ("status", "outcome", "prompts", "checked")}
    if (
        item != expected | result
        or result["status"] not in ("skipped", "fail")
        or result["outcome"] not in LOCAL_PROGRAM_OUTCOMES
        or type(result["prompts"]) is not int
        or not 0 <= result["prompts"] < 100
        or type(result["checked"]) is not bool
    ):
        return None
    return expected | result


def local_program_entry(report, current, review, today, source=None):
    row = {"name": "peerdrop-app local window", "report": source, "assessment": "unknown"}
    if not isinstance(report, dict) or report.get("format") != "peerdrop-local-window/1":
        return row
    try:
        tested = date.fromisoformat(report["observed"])
    except (KeyError, TypeError, ValueError):
        return row
    contract, app_build, programs = (report.get(key) for key in ("contract_blake3", "app_build", "programs"))
    if (
        tested > today
        or report.get("interface") != APP_INTERFACE["contract"]
        or report.get("interface_status") not in ("draft", APP_INTERFACE["status"])
        or report.get("wire") != "/peerdrop/2"
        or report.get("platform")
        not in ("linux-x86_64", "linux-aarch64", "windows-x86_64", "darwin-arm64", "darwin-x86_64")
        or report.get("scope") != "loopback"
        or not isinstance(contract, str)
        or not re.fullmatch(r"[0-9a-f]{64}", contract)
        or not isinstance(app_build, dict)
        or app_build.get("file") != "interop/local/app.py"
        or not isinstance(app_build.get("sha256"), str)
        or not re.fullmatch(r"[0-9a-f]{64}", app_build["sha256"])
        or not isinstance(programs, dict)
        or set(programs) != {"oldest", "previous", "current"}
    ):
        return row
    clean_programs = {}
    for slot in ("oldest", "previous", "current"):
        info = programs[slot]
        if (
            not isinstance(info, dict)
            or not isinstance(info.get("version"), str)
            or not re.fullmatch(r"[0-9]{1,4}(\.[0-9]{1,4}){2}", info["version"])
            or not isinstance(info.get("binary_sha256"), str)
            or not re.fullmatch(r"[0-9a-f]{64}", info["binary_sha256"])
        ):
            return row
        clean_programs[slot] = {"version": info["version"], "binary_sha256": info["binary_sha256"]}
    if len({info["binary_sha256"] for info in clean_programs.values()}) != 3:
        return row
    planned = list(window_cases({slot: info["version"] for slot, info in clean_programs.items()}))
    known = {case["id"]: case for _, case in planned}
    raw_cases = report.get("cases")
    if not isinstance(raw_cases, list):
        return row
    cases = {}
    for item in raw_cases:
        name = item.get("id") if isinstance(item, dict) else None
        if not isinstance(name, str) or name not in known or name in cases:
            return row
        cases[name] = window_case(item, known[name])
        if cases[name] is None:
            return row
    summary = {s: sum(c["status"] == s for c in cases.values()) for s in LOCAL_PROGRAM_STATUSES}
    if report.get("summary") != summary:
        return row
    decision = review_status(report, review, today)
    if decision and decision != "independent":
        status = decision
    elif summary["fail"]:
        status = "failed"
    elif any(required and cases.get(case["id"]) != case for required, case in planned):
        status = "incomplete"
    elif contract != current:
        status = "historical"
    elif report["interface_status"] == "draft":
        status = "draft-self-reported"
    else:
        status = "self-reported"
    return row | {
        "report_blake3": fingerprint(report),
        "tested": tested.isoformat(),
        "platform": report["platform"],
        "scope": report["scope"],
        "interface": report["interface"],
        "interface_status": report["interface_status"],
        "app_build": {"file": app_build["file"], "sha256": app_build["sha256"]},
        "programs": clean_programs,
        "wire": report["wire"],
        "contract_blake3": contract,
        "summary": summary,
        "assessment": status,
        "cases": list(cases.values()),
    }


def libraries():
    for name, about in LIBRARIES.items():
        manifest = tomllib.loads((ROOT / about["manifest"]).read_text("utf-8"))
        package = manifest.get("package") or manifest["project"]
        yield {
            "name": name,
            "published": False,
            **about,
            "version": package["version"],
            "maintainer": "Today20092/peerdrop",
            "license": "MIT OR Apache-2.0",
            "binding": "iroh",
        }


def badge(name, version, assessment, tested):
    """An SVG for one build. Only a reviewed, current result is green."""
    good = assessment in ("verified-role", "reproduced-pair")
    color = "#1a7f37" if good else "#b42318" if assessment == "failed" else "#57606a"
    left, right = f"{name} {version or 'unknown'}", f"{assessment} {tested or 'undated'}"
    a, b = (12 + 7 * len(text) for text in (left, right))
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{a + b}" height="20" role="img" '
        f'aria-label="{left}: {right}"><path fill="#24292f" d="M0 0h{a}v20H0z"/>'
        f'<path fill="{color}" d="M{a} 0h{b}v20H{a}z"/>'
        '<g fill="#fff" font-family="monospace" font-size="11">'
        f'<text x="6" y="14" textLength="{a - 12}">{left}</text>'
        f'<text x="{a + 6}" y="14" textLength="{b - 12}">{right}</text></g></svg>\n'
    )


def badges(data):
    """A file name and its SVG for every readable role and pair report."""
    for row in data["roles"]:
        if "version" in row:
            yield f"{row['name']}.svg", badge(row["name"], row["version"], row["assessment"], row["tested"])
    for row in data["pairs"]:
        if "builds" in row:
            builds = row["builds"]
            versions = " + ".join(f"{side} {builds[side].get('version') or 'unknown'}" for side in ("rust", "python"))
            yield (
                f"pair-{row['report_blake3'][:12]}.svg",
                badge(row["platform"], versions, row["assessment"], row["tested"]),
            )


def read(path):
    try:
        return json.loads(path.read_text("utf-8-sig"))
    except (OSError, ValueError):
        return None


def directory(folder=OUT, *, pairs=(), local_programs=(), reviews=None, today=None, search=""):
    current, today = kit.contract(), today or datetime.now(UTC).date()

    def review(report):
        return reviews.get(fingerprint(report)) if reviews else None

    roles = []
    for name in ROLES:
        report = read(folder / f"{name}.json")
        roles.append(entry(name, report, current, review(report), today))
    history = []
    local_history = []
    if folder.resolve() == OUT.resolve():
        for source in PAIR_REPORTS:
            report = read(OUT / source)
            history.append(pair_entry(report, current, review(report), today, source))
        for source in LOCAL_PROGRAM_REPORTS:
            report = read(OUT / source)
            local_history.append(local_program_entry(report, current, review(report), today, source))
    for path in pairs:
        report = read(path)
        history.append(pair_entry(report, current, review(report), today))
    for path in local_programs:
        report = read(path)
        local_history.append(local_program_entry(report, current, review(report), today))
    features = [
        {
            "name": name,
            "status": "stable",
            "report": "../peerdrop-v2.md#43-capabilities",
            "required_by": sorted(
                role for role, claim in PROFILES["claims"].items() if name in claim.get("requires", [])
            ),
        }
        for name in PROFILES["features"]
    ]
    features.extend(
        {
            "name": name,
            "status": "experimental",
            "limit": limit,
            "needs": needs,
            "report": "../../extensions.md#where-the-experiments-are-now",
        }
        for name, (limit, needs) in EXPERIMENTS.items()
    )
    sections = {
        "libraries": list(libraries()),
        "roles": roles,
        "pairs": history,
        "local_programs": local_history,
        "bridges": [{"name": name, **pin, "report": "bridges/targets.json"} for name, pin in TARGETS.items()],
        "capabilities": features,
    }
    if search:
        for key, rows in sections.items():
            sections[key] = [row for row in rows if search.casefold() in json.dumps(row, sort_keys=True).casefold()]
    return {
        "version": 2,
        "profile": PROFILES["id"],
        "contract_blake3": current,
        "policies": {
            "versions": "../../versioning.md",
            "extensions": "../../extensions.md",
            "reservations": "../fixtures/experiments-v2.json",
            "review": "directory.md",
            "local_programs": "local-programs.md",
            "measurements": "../../benchmarks/perf.md",
            "trials": "../../benchmarks/trials.md",
            "trial_records": ["../../benchmarks/transfer-example.json", "../../benchmarks/agent-example.json"],
            "decisions": "../../extensions.md#decisions",
            "examples": "../minimal-v2.md",
        },
        **sections,
    }


def table(data):
    """Render the same filtered records. Keep full hashes in the JSON feed."""
    yield "# PeerDrop interoperability dashboard"
    yield ""
    yield f"Current contract `{data['contract_blake3']}`. Each label covers one build and role or pair."
    yield "Read the [assessment rules](directory.md) or [try an example](../minimal-v2.md)."
    yield "A saved result means the peer committed the file. A handoff cannot confirm a final save."
    yield ""
    yield "## Libraries"
    yield ""
    yield "[Where to get each package and how it was tested](../../bindings/packages.md)."
    yield ""
    yield "| Library | Tested on | Sides | Storage | Limits |"
    yield "| --- | --- | --- | --- | --- |"
    for row in data["libraries"]:
        yield (
            f"| [{row['name']}]({row['example']}) {row['version']} | {', '.join(row['platforms'])} | "
            f"{' and '.join(row['sides'])} | {row['storage']} | {row['limits']} |"
        )
    yield ""
    yield "## Role reports"
    for row in data["roles"]:
        yield ""
        yield f"### {row['name']} {row.get('version', 'unknown')}"
        yield ""
        if "report" not in row:
            yield "Unknown. No readable report for this role."
            continue
        sides = " and ".join(row["sides"])
        yield f"[`{row['assessment']}`]({row['report']}) · {row['role']} · {sides} · {row['storage']}"
        yield ""
        yield f"- Tested {row['tested']} on {row['platform'] or 'an unrecorded platform'} with {row['binding']}. The kit reported `{row['reported']}`."
        revision = (row["revision"] or "unknown")[:12]
        yield f"- Build `{revision}`, kit {row['kit'] or 'unknown'}, contract `{row['contract_blake3'][:12]}`."
        yield f"- {row['maintainer'] or 'Unmaintained trial'} · {row['license']}"
        yield f"- Limits: {row['limits']}."
        if row["manual_checks"] is None:
            yield "- Manual coverage unknown."
        else:
            yield f"- Manual checks ({row['manual_checks']}): {', '.join(row['manual_rules']) or 'none'}."
    yield ""
    yield "## Rust CLI and Python pair history"
    for row in data["pairs"]:
        yield ""
        label = row.get("report_blake3", "unknown")[:12]
        ref = f"[{label}]({row['report']})" if row["report"] else label
        yield f"### {row.get('platform', 'Unknown platform')} · {label}"
        yield ""
        yield f"Report {ref} · `{row['assessment']}`"
        if "builds" not in row:
            continue
        yield ""
        yield f"Matrix {row['version']}, {row['platform']}, {row['binding']}, {row['network']}, {row['storage']}. Tested {row['tested'] or 'unknown'}. Kit {row['kit']}, contract {row['contract_blake3'][:12]}."
        yield ""
        for name, build in row["builds"].items():
            yield f"- {name} {build.get('version') or 'unknown'}, {build['blake3'][:12]} at {(build['revision'] or 'unknown')[:12]}"
        yield ""
        yield "| Case | Sender to receiver | Result | Negotiated |"
        yield "| --- | --- | --- | --- |"
        for cell in row["cells"]:
            names = ", ".join(cell.get("negotiated", [])) or "unknown"
            yield f"| {cell.get('case', 'file')} | {cell['sender']} to {cell['receiver']} | {cell['status']} | {names} |"
        yield ""
        if row.get("outside_focus"):
            yield "Outside this run"
            yield ""
            for job, reason in row["outside_focus"].items():
                yield f"- {job} ({reason})"
            yield ""
    yield "## App interface and local program upgrades"
    yield ""
    yield "Read the [draft support rules and trial notes](local-programs.md). Unsupported, skipped and failed cases stay separate."
    for row in data["local_programs"]:
        yield ""
        label = row.get("report_blake3", "unknown")[:12]
        ref = f"[{label}]({row['report']})" if row["report"] else label
        yield f"### {row.get('interface', 'unknown')} ({row.get('interface_status', 'unknown')}) · {row.get('platform', 'unknown')} · {label}"
        yield ""
        yield f"Report {ref} · `{row['assessment']}`"
        if "programs" not in row:
            continue
        yield ""
        summary = row["summary"]
        yield (
            f"Tested {row['tested']} over {row['scope']} with wire `{row['wire']}`, contract `{row['contract_blake3'][:12]}`, "
            f"app `{row['app_build']['file']}` (`{row['app_build']['sha256'][:12]}`). "
            f"Pass: {summary['pass']}, unsupported: {summary['unsupported']}, skipped: {summary['skipped']}, fail: {summary['fail']}."
        )
        yield ""
        for slot in ("oldest", "previous", "current"):
            prog = row["programs"][slot]
            yield f"- {slot}: `peerdrop` {prog['version']} (`{prog['binary_sha256'][:12]}`)"
        yield ""
        yield "| Case | Direction | Programs | Interface | Adapter | Wire | Status | Outcome |"
        yield "| --- | --- | --- | --- | --- | --- | --- | --- |"
        for item in row["cases"]:
            adapter_label = item["adapter_version"] or "native"
            wire_label = item["wire"] or "none"
            yield (
                f"| {item['id']} | {item['direction']} | {item['from_program']} -> {item['to_program']} | "
                f"{item['app_interface']} | {adapter_label} | {wire_label} | {item['status']} | {item['outcome']} |"
            )
    yield ""
    yield "## External targets"
    yield ""
    for row in data["bridges"]:
        yield f"- [{row['name']} {row['release']}]({row['report']}) ({row['protocol']}, {row['evidence']})"
    yield ""
    yield "## Capabilities and experiments"
    yield ""
    yield f"Check the [reserved names]({data['policies']['reservations']}) before choosing an app name."
    yield "That list also covers message types and fields."
    yield ""
    yield "| Name | Status | Scope |"
    yield "| --- | --- | --- |"
    for row in data["capabilities"]:
        if "limit" in row:
            scope = row["limit"] + (f", needs {row['needs']}" if row["needs"] else "")
        else:
            scope = "Required by " + ", ".join(row["required_by"]) if row["required_by"] else "Optional"
        yield f"| [{row['name']}]({row['report']}) | {row['status']} | {scope} |"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reports", type=Path, default=OUT)
    parser.add_argument(
        "--pair", action="append", type=Path, default=[], help="add a local pair report, repeat for history"
    )
    parser.add_argument(
        "--local-program", action="append", type=Path, default=[], help="add a report from interop/studies/upgrade.py"
    )
    parser.add_argument("--reviews", type=Path, help="local decisions keyed by report digest")
    parser.add_argument("--search", default="", help="case-insensitive substring in a public record")
    parser.add_argument("--table", action="store_true", help="write Markdown instead of JSON")
    parser.add_argument("--badges", type=Path, metavar="FOLDER", help="also write an SVG for each report there")
    args = parser.parse_args()
    records = read(args.reviews) if args.reviews else {}
    if not isinstance(records, dict) or any(
        not isinstance(record, dict) or record.get("report_blake3") != key or not re.fullmatch("[0-9a-f]{64}", key)
        for key, record in records.items()
    ):
        parser.error("cannot read review decisions")
    data = directory(
        args.reports, pairs=args.pair, local_programs=args.local_program, reviews=records, search=args.search
    )
    if args.badges:
        args.badges.mkdir(parents=True, exist_ok=True)
        for name, svg in badges(data):
            (args.badges / name).write_text(svg, "utf-8", newline="\n")
    print("\n".join(table(data)) if args.table else json.dumps(data, indent=2))
