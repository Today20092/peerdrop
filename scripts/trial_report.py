"""Score sanitized observations offline. No agents, transfers or private logs are opened."""

import argparse
import json
import re
from collections import Counter
from pathlib import Path

from perf import percentile

SOURCES = {"synthetic", "simulation", "hardware"}
MATCH = {
    "direction": {"a-to-b", "b-to-a"},
    "cache": {"cold", "warm"},
    "route": {"loopback", "lan", "wan", "relay", "hotspot", "constrained"},
    "storage": {"disk", "memory", "download", "opfs"},
    "receipt": {"saved", "received", "sent"},
    "consent": {"automatic", "manual"},
}
PHASES = {"discovery_us", "connection_us", "first_byte_us", "receipt_us"}
OPTIONAL = {"usable_us", "cpu_ms", "peak_rss_bytes", "energy_mwh", "retry_us", "redundant_bytes", "consent_us"}
COUNTERS = {"calls", "retries", "input_tokens", "output_tokens", "elapsed_ms", "interventions", "cost_microusd"}
TRACKS = {"cli", "sdk", "application", "independent"}
REFERENCES = {"guide", "spec", "schema", "fixtures", "kit", "cli", "sdk", "skill", "examples", "source"}
SETUP = {"source", "model", "version", "toolchain", "os", "network", "cold", "preinstalled", "references"}


def require(valid):
    if not valid:
        raise ValueError("invalid trial record")


def count(value):
    return type(value) is int and 0 <= value < 2**63


def label(value):
    """Public IDs start with a letter. Dots are allowed only in numeric versions."""
    return (
        isinstance(value, str)
        and len(value) <= 48
        and re.fullmatch(r"[a-zA-Z][a-zA-Z0-9-]*(?:[0-9]\.[0-9]+(?:\.[0-9]+)?(?:-[a-zA-Z0-9-]+)?)?", value)
    )


def version(value):
    return isinstance(value, str) and re.fullmatch(
        r"v?[0-9]+(?:\.[0-9]+){1,2}(?:-rc[0-9]+)?|[a-f0-9]{40}|[a-f0-9]{64}", value
    )


def transfer(run):
    case = run["case"]
    require(set(run) == {"app", "version", "case", "samples"})
    require(label(run["app"]) and version(run["version"]))
    require(set(case) == MATCH.keys() | {"environment", "payload", "bytes", "files", "trials", "timeout_ms", "source"})
    require(case["source"] in SOURCES and label(case["environment"]) and label(case["payload"]))
    require(all(case[k] in options for k, options in MATCH.items()))
    require(all(count(case[k]) and case[k] > 0 for k in ("bytes", "files", "trials", "timeout_ms")))
    samples = run["samples"]
    require(isinstance(samples, list) and len(samples) <= case["trials"])
    outcomes = Counter(missing=case["trials"] - len(samples))
    times = []
    for sample in samples:
        if sample is None:
            outcomes["missing"] += 1
            continue
        require(set(sample) <= PHASES | OPTIONAL | {"outcome"})
        outcome = sample["outcome"]
        require(outcome in {"ok", "failed", "timeout"})
        require(all(value is None or count(value) for k, value in sample.items() if k != "outcome"))
        if outcome != "ok":
            outcomes[outcome] += 1
            continue
        if not all(count(sample.get(k)) for k in PHASES):
            outcomes["missing"] += 1
            continue
        if case["cache"] == "warm":
            require(sample["discovery_us"] == sample["connection_us"] == 0)
        total = sum(sample[k] for k in PHASES)
        require(total > 0)
        if total > case["timeout_ms"] * 1000:
            outcomes["timeout"] += 1
            continue
        outcomes["ok"] += 1
        times.append(total)
    return {
        "app": run["app"],
        "version": run["version"],
        "case": case,
        "outcomes": dict(outcomes),
        "successes": len(times),
        "planned": case["trials"],
        "median_us": percentile(times, 0.5) if times else None,
        "p95_us": percentile(times, 0.95) if times else None,
    }


def transfers(runs):
    require(len(runs) == 2)
    a, b = map(transfer, runs)
    mismatched = sorted(k for k in a["case"] if a["case"][k] != b["case"][k])
    complete = all(row["successes"] == row["planned"] for row in (a, b))
    verdict = "incomparable" if mismatched else "comparable" if complete else "incomplete"
    return {"rows": [a, b], "comparison": verdict, "different": mismatched}


def agent(run):
    fields = SETUP | {"track", "claimed", "observation"}
    require(fields <= run.keys() <= fields | COUNTERS)
    require(run["track"] in TRACKS and run["source"] in SOURCES)
    require(type(run["cold"]) is bool and type(run["claimed"]) is bool)
    require(version(run["version"]) and all(label(run[k]) for k in ("model", "toolchain", "os")))
    require(run["network"] in {"offline", "loopback", "lan", "internet"})
    for key in ("preinstalled", "references"):
        require(isinstance(run[key], list) and all(label(x) for x in run[key]))
        require(len(set(run[key])) == len(run[key]))
    require(set(run["references"]) <= REFERENCES)
    require(all(run.get(k) is None or count(run[k]) for k in COUNTERS))
    proof = run["observation"]
    reasons = []
    if run["track"] == "independent" and {"source", "cli", "sdk"}.intersection(run["references"]):
        reasons.append("implementation-access")
    if proof is None:
        reasons.append("unverified")
    else:
        require(set(proof) == {"bytes_match", "receipt", "copies", "independent"})
        require(type(proof["independent"]) is bool and type(proof["bytes_match"]) is bool)
        require(proof["receipt"] in {"saved", "received", "unconfirmed"} and count(proof["copies"]))
        if not proof["independent"]:
            reasons.append("unverified")
        if not proof["bytes_match"]:
            reasons.append("wrong-bytes")
        if proof["receipt"] != "saved":
            reasons.append(proof["receipt"])
        if proof["copies"] != 1:
            reasons.append("duplicate" if proof["copies"] else "missing-copy")
    if run.get("interventions"):
        reasons.append("assisted")
    missing = sorted(k for k in COUNTERS if run.get(k) is None)
    if set(missing) - {"cost_microusd"}:
        reasons.append("incomplete")
    row = {key: run.get(key) for key in sorted(fields | COUNTERS)}
    return {**row, "missing": missing, "reasons": reasons, "clean": not reasons}


def summarize(data):
    require(set(data) == {"v", "kind", "runs"} and type(data["v"]) is int and data["v"] == 1)
    runs = data["runs"]
    require(isinstance(runs, list) and runs)
    if data["kind"] == "transfer":
        report = transfers(runs)
    else:
        require(data["kind"] == "agent")
        rows = [agent(r) for r in runs]
        setups, totals = {}, {}
        for row in rows:
            track = row["track"]
            setup = {k: row[k] for k in SETUP}
            require(setups.setdefault(track, setup) == setup)
            count = totals.setdefault(track, {"clean": 0, "trials": 0})
            count["trials"] += 1
            count["clean"] += int(row["clean"])
        report = {"rows": rows, "by_track": totals}
    return {"v": 1, "kind": data["kind"], **report}


def table(report):
    if report["kind"] == "transfer":
        yield f"Comparison **{report['comparison']}**"
        if report["different"]:
            yield "Different fields include " + ", ".join(report["different"])
        yield ""
        yield "| Source | App | Success | Median µs | p95 µs | Missing | Timeout | Failed |"
        yield "| --- | --- | --- | --- | --- | --- | --- | --- |"
        for row in report["rows"]:
            counts = row["outcomes"]
            yield (
                f"| {row['case']['source']} | {row['app']} {row['version']} | {row['successes']}/{row['planned']} "
                f"| {row['median_us'] or '—'} | {row['p95_us'] or '—'} | {counts['missing']} "
                f"| {counts.get('timeout', 0)} | {counts.get('failed', 0)} |"
            )
    else:
        yield "| Source | Track | Claimed | Verified clean | Observations |"
        yield "| --- | --- | --- | --- | --- |"
        for row in report["rows"]:
            reasons = ", ".join(row["reasons"]) or "one saved copy"
            yield f"| {row['source']} | {row['track']} | {row['claimed']} | {row['clean']} | {reasons} |"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sample", type=Path)
    parser.add_argument("--table", action="store_true")
    args = parser.parse_args()
    try:
        report = summarize(json.loads(args.sample.read_text("utf-8")))
    except (OSError, KeyError, TypeError, AttributeError, ValueError):
        parser.error("invalid or unreadable sanitized trial data")
    print("\n".join(table(report)) if args.table else json.dumps(report, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
