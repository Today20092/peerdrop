"""Summarize paired base/candidate transfer timings for one route and one workload.

Each sample is one run: {"pair": 1-based int, "build": "base" | "candidate", "ok": bool,
"seconds": float, "bytes": int}. A pair counts only when it holds exactly one good base run and
one good candidate run. A missing, failed or doubled run makes the pair, and the report, incomplete.
The verdict is one of: incomplete, smoke (a single pair), noisy (base runs spread over more than
NOISE of their median), regression (candidate more than REGRESSION slower in time or rate), pass.
Only "pass" passes; regression and noise are reported as flags whatever the verdict.
"""

import math
import statistics

BUILDS = ("base", "candidate")
MIB = 1024 * 1024
REGRESSION = 0.10
NOISE = 0.20


def _good(row: dict) -> bool:
    seconds, size = row.get("seconds"), row.get("bytes")
    return (
        row.get("ok") is True
        and isinstance(seconds, (int, float))
        and not isinstance(seconds, bool)
        and math.isfinite(seconds)
        and seconds > 0
        and isinstance(size, int)
        and not isinstance(size, bool)
        and size >= 0
    )


def _change(base: float | None, candidate: float | None) -> float | None:
    if base is None or candidate is None or base == 0:
        return None
    return (candidate - base) / base


def summarize(samples: list[dict], pairs: int) -> dict:
    if isinstance(pairs, bool) or not isinstance(pairs, int) or pairs < 1:
        raise ValueError("pairs must be a positive integer")
    runs: dict[int, dict[str, list[dict]]] = {p: {b: [] for b in BUILDS} for p in range(1, pairs + 1)}
    for row in samples:
        pair, build = row.get("pair"), row.get("build")
        if isinstance(pair, bool) or not isinstance(pair, int) or not 1 <= pair <= pairs:
            raise ValueError(f"pair out of range: {pair!r}")
        if build not in BUILDS:
            raise ValueError(f"unknown build: {build!r}")
        runs[pair][build].append(row)

    complete, failed, missing = [], [], []
    for pair, by_build in runs.items():
        if any(not rows for rows in by_build.values()):
            missing.append(pair)
        elif all(len(rows) == 1 and _good(rows[0]) for rows in by_build.values()):
            complete.append(pair)
        else:
            failed.append(pair)

    builds: dict[str, dict[str, float | None]] = {}
    base_span = None
    for build in BUILDS:
        rows = [runs[p][build][0] for p in complete]
        seconds = [r["seconds"] for r in rows]
        rates = [r["bytes"] / MIB / r["seconds"] for r in rows]
        builds[build] = {
            "median_seconds": statistics.median(seconds) if seconds else None,
            "median_mib_s": statistics.median(rates) if rates else None,
            "min_seconds": min(seconds) if seconds else None,
            "max_seconds": max(seconds) if seconds else None,
        }
        if build == "base" and seconds:
            base_span = (max(seconds) - min(seconds)) / statistics.median(seconds)
    base, candidate = builds["base"], builds["candidate"]
    seconds_change = _change(base["median_seconds"], candidate["median_seconds"])
    rate_change = _change(base["median_mib_s"], candidate["median_mib_s"])

    regression = (seconds_change is not None and seconds_change > REGRESSION) or (
        rate_change is not None and rate_change < -REGRESSION
    )
    noisy = base_span is not None and base_span > NOISE
    if failed or missing or len({row.get("bytes") for row in samples if _good(row)}) > 1:
        verdict = "incomplete"
    elif pairs == 1:
        verdict = "smoke"
    elif noisy:
        verdict = "noisy"
    elif regression:
        verdict = "regression"
    else:
        verdict = "pass"
    return {
        "pairs": pairs,
        "complete_pairs": complete,
        "failed_pairs": failed,
        "missing_pairs": missing,
        "builds": builds,
        "seconds_change": seconds_change,
        "mib_s_change": rate_change,
        "base_span": base_span,
        "regression": regression,
        "noisy": noisy,
        "verdict": verdict,
        "passed": verdict == "pass",
    }
