"""Is this checkout slower than its base? Builds both, runs them on this machine, and compares.

    python scripts/perf.py                    # base: where this branch left main
    python scripts/perf.py --base REV         # any commit; CI gives the pull request's base
    python scripts/perf.py --slowdown 20      # the candidate waits 20 ms before the first byte and after each MiB
    python scripts/perf.py --calibrate docs/benchmarks/perf/control-*.json  # tolerances from control runs

It runs base, candidate, base again, each with the same fixed warmups and repetitions
(`ttfb --perf`), and compares small-file p95 startup and median useful bytes per second.
The two base runs differing by more than the tolerance is noise, and missing samples make the
run incomplete: both are reported apart and fail nothing. Exit 1 only when the candidate is slower.
`docs/benchmarks/perf.md` explains it.
"""

import argparse
import json
import math
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
TOLERANCE = ROOT / "docs" / "benchmarks" / "perf-tolerance.json"
BENCH = pathlib.Path("crates", "peerdrop", "benches", "ttfb.rs")
# One side takes about 10 s; a stuck one counts as incomplete.
RUN_LIMIT = 300
# Lower is better for startup, higher for bytes per second.
METRICS = {"startup_p95_us": "small-file p95 startup (µs)", "bytes_per_s_median": "bulk median useful bytes/s"}
NAMES = ("base", "candidate", "base again")
# The repetitions `ttfb --perf` measures (`PERF` in ttfb.rs) and the field each metric reads.
REQUIRED = {"small": (40, "startup_us"), "bulk": (10, "bytes_per_s")}


def git(*args):
    output = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, check=True).stdout
    return output.rstrip(b"\n").decode(errors="replace")


def unread(path):
    """Documentation, its site index and update notes."""
    if not path.isascii() or not path.isprintable():
        return False
    folder, _, name = path.rpartition("/")
    if name.endswith(".md"):
        return folder in ("", "docs") or folder.startswith("docs/")
    return path == "site/src/data/docs.ts" or (folder == "site/src/data/updates" and name.endswith(".json"))


def same_build(base):
    """Whether the base builds the same `ttfb` as this checkout, so one build can serve as both.

    Only with nothing uncommitted or untracked, and every changed path `unread`. A rename counts
    as its two paths, so moving a file out of the build is a change to the build.
    """
    if git("status", "--porcelain", "--untracked-files=normal"):
        return False
    changed = [path for path in git("diff", "--name-only", "--no-renames", "-z", base, "HEAD").split("\0") if path]
    if not all(map(unread, changed)):
        return False
    if not changed:
        return True
    if git("ls-files", "--", "*build.rs"):
        return False
    # Look for even a multiline include in the crate that builds ttfb.
    # shortcut: revisit if a macro starts constructing document names at compile time.
    names = "\n".join(path.rpartition("/")[2] + '"' for path in changed)
    found = subprocess.run(
        ["git", "grep", "-qiF", "-f", "-", "--", "crates/peerdrop/*.rs"], cwd=ROOT, input=names.encode()
    )
    return found.returncode == 1


def percentile(values, p):
    """Nearest rank, as the benchmark computes it."""
    ordered = sorted(values)
    return ordered[max(math.ceil(p * len(ordered)), 1) - 1]


def usable(value):
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value) and value > 0


def samples_for(cases, name):
    case = cases.get(name)
    rows = case.get("samples") if isinstance(case, dict) else None
    return [row if isinstance(row, dict) else {} for row in rows] if isinstance(rows, list) else []


def stats(run):
    """The two numbers of one run, or why it has none."""
    if "error" in run:
        return {"incomplete": run["error"]}
    cases = run.get("cases") if isinstance(run.get("cases"), dict) else {}
    samples = {name: samples_for(cases, name) for name in REQUIRED}
    bad = sum(s.get("outcome") != "ok" for case in samples.values() for s in case)
    if bad:
        return {"incomplete": f"{bad} trials timed out or failed"}
    for name, (count, field) in REQUIRED.items():
        if name not in cases:
            return {"incomplete": f"no {name} case"}
        if len(samples[name]) != count:
            return {"incomplete": f"{len(samples[name])} {name} samples, not {count}"}
        if not all(usable(s.get(field)) for s in samples[name]):
            return {"incomplete": f"a {name} sample has no usable {field}"}
    return {
        "startup_p95_us": percentile([s["startup_us"] for s in samples["small"]], 0.95),
        "bytes_per_s_median": percentile([s["bytes_per_s"] for s in samples["bulk"]], 0.5),
    }


def spread(values):
    return (max(values) - min(values)) / min(values)


def judge(runs, tolerance):
    """`runs`: base, candidate, base again. Returns the verdict and the numbers behind it."""
    numbers = [stats(run) for run in runs]
    networks = {run.get("network") for run in runs if "error" not in run}
    if why := [f"{name}: {n['incomplete']}" for name, n in zip(NAMES, numbers) if "incomplete" in n]:
        return "incomplete", numbers, why
    if len(networks) != 1 or not tolerance.get(network := networks.pop()):
        return "incomplete", numbers, [f"no tolerance for the network {sorted(map(str, networks)) or network}"]
    limits = tolerance[network]
    base, candidate, again = numbers
    noisy = [
        f"the two base runs differ by more than {limits[m]:.0%} in {METRICS[m]}"
        for m in METRICS
        if spread([base[m], again[m]]) > limits[m]
    ]
    # Measured against the worse base run, a slowdown stands even when the bases disagree.
    slower = {}
    worst_startup = max(base["startup_p95_us"], again["startup_p95_us"])
    if candidate["startup_p95_us"] > worst_startup * (1 + limits["startup_p95_us"]):
        # A late p95 is a slowdown only if the typical start is late too: on a shared runner a few
        # of 40 starts may wait for the machine.
        typical = [percentile([s["startup_us"] for s in run["cases"]["small"]["samples"]], 0.5) for run in runs]
        if typical[1] > max(typical[0], typical[2]) * (1 + limits["startup_p95_us"]):
            slower["startup_p95_us"] = f"{candidate['startup_p95_us']} against at most {worst_startup}"
        else:
            noisy.append(
                f"the candidate's p95 start of {candidate['startup_p95_us']} µs comes from a few late starts: its median is {typical[1]} µs"
            )
    worst_speed = min(base["bytes_per_s_median"], again["bytes_per_s_median"])
    if candidate["bytes_per_s_median"] * (1 + limits["bytes_per_s_median"]) < worst_speed:
        # A slow median is a slowdown only if even the candidate's fastest trial is slow: on a shared
        # runner whole stretches of trials run at half speed.
        fastest = max(s["bytes_per_s"] for s in runs[1]["cases"]["bulk"]["samples"])
        if fastest * (1 + limits["bytes_per_s_median"]) < worst_speed:
            slower["bytes_per_s_median"] = f"{candidate['bytes_per_s_median']} against at least {worst_speed}"
        else:
            noisy.append(
                f"the candidate's own trials reach {fastest} bytes/s, so its median of {candidate['bytes_per_s_median']} is noise"
            )
    if slower:
        candidate["regressions"] = set(slower)
        return "slower", numbers, [f"{METRICS[key]}: {detail}" for key, detail in slower.items()] + noisy
    return ("noisy", numbers, noisy) if noisy else ("quiet", numbers, [])


def confirmed(judged, measure_again, tolerance):
    """A slow stretch of a shared runner can cover one whole run, so a slowdown counts only if a
    second measurement shows it too."""
    verdict, numbers, why = judged
    if verdict != "slower":
        return judged
    second, repeated, second_why = judge(measure_again(), tolerance)
    if second == "incomplete":
        return second, numbers, [*why, *[f"repeat incomplete: {reason}" for reason in second_why]]
    if second == "slower":
        if numbers[1]["regressions"].isdisjoint(repeated[1]["regressions"]):
            return "noisy", numbers, [*why, f"a different metric slowed down on repeat: {'; '.join(second_why)}"]
        return verdict, numbers, [*why, f"measured again, still slower: {'; '.join(second_why)}"]
    return "noisy", numbers, [*why, f"measured again, it was {second}, so the first run is noise"]


def calibrate(controls):
    """Each metric's tolerance: half again the largest spread among the runs of one control, in steps of 5 %."""
    numbers = [[stats(run) for run in runs] for runs in controls]
    if why := [n["incomplete"] for runs in numbers for n in runs if "incomplete" in n]:
        raise ValueError(f"a control run is incomplete: {'; '.join(why)}")
    largest = {m: max(spread([n[m] for n in runs]) for runs in numbers) for m in METRICS}
    return {m: math.ceil(v * 1.5 * 20) / 20 for m, v in largest.items()}


def report(verdict, numbers, why, runs, base, slowdown):
    network = next((run["network"] for run in runs if "network" in run), "unknown")
    lines = [
        f"## Transfer speed: {verdict}",
        "",
        f"Network: **{network}**. Both peers run in one process, so the packets never leave this machine."
        if network == "loopback"
        else f"Network: **{network}**.",
        "Tolerances come from loopback control runs only; real hardware (#34) is not measured yet.",
        "",
        *[f"- {line}" for line in why],
        "",
        "| Run | " + " | ".join(METRICS.values()) + " |",
        "| --- | --- | --- |",
        *[f"| {name} | " + " | ".join(str(n.get(m, "–")) for m in METRICS) + " |" for name, n in zip(NAMES, numbers)],
        "",
        "Raw samples, in run order:",
        "",
    ]
    for name, run in zip(NAMES, runs):
        if "error" in run:
            lines.append(f"- {name}: {run['error']}")
            continue
        # An incomplete run is shown as it came, so its gaps can be seen.
        cases = run.get("cases") if isinstance(run.get("cases"), dict) else {}
        startup, speed = ([s.get(field) for s in samples_for(cases, case)] for case, (_, field) in REQUIRED.items())
        lines.append(f"- {name}: startup µs {startup}; bytes/s {speed}")
    again = f"python scripts/perf.py --base {base}" + (f" --slowdown {slowdown}" if slowdown else "")
    lines += ["", f"Run it again here or on your own computer: `{again}` (see docs/benchmarks/perf.md)."]
    return "\n".join(lines) + "\n"


def mark_baseline(manifest):
    """Give the temporary checkout its own Cargo artifact key, sharing dependencies.

    A new worktree has newer source timestamps. With the same package and
    features, a subsequent local build can reuse that worktree's library.
    Only the disposable base manifest gets this empty feature.
    """
    feature = "_peerdrop_perf_base"
    lines = manifest.read_text(encoding="utf-8").splitlines()
    for i, line in enumerate(lines):
        if line.partition("#")[0].strip() == "[features]":
            lines.insert(i + 1, f"{feature} = []")
            break
    else:
        lines.extend(["", "[features]", f"{feature} = []"])
    manifest.write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
    return feature


def build(tree, target, into, *, baseline=False):
    """The optimised `ttfb` benchmark of `tree`, copied to `into`."""
    command = ["cargo", "bench", "--locked", "-p", "peerdrop", "--bench", "ttfb", "--no-run", "--message-format=json"]
    if baseline:
        command.extend(["--features", mark_baseline((tree / BENCH).parents[1] / "Cargo.toml")])
    done = subprocess.run(
        command, cwd=tree, env=os.environ | {"CARGO_TARGET_DIR": str(target)}, capture_output=True, text=True
    )
    for line in done.stdout.splitlines():
        message = json.loads(line)
        if (
            message.get("reason") == "compiler-artifact"
            and message["target"]["name"] == "ttfb"
            and message.get("executable")
        ):
            return shutil.copy(message["executable"], into)
    sys.stderr.write(done.stderr[-4000:])
    return None


def run(program, out, slowdown=0):
    if program is None:
        return {"error": "did not build"}
    command = [program, "--bench", "--perf", "--out", str(out), "--slowdown", str(slowdown)]
    try:
        done = subprocess.run(command, capture_output=True, text=True, timeout=RUN_LIMIT)
    except subprocess.TimeoutExpired:
        return {"error": f"took more than {RUN_LIMIT} s"}
    if done.returncode:
        return {"error": f"exit {done.returncode}: {done.stderr.strip()[-300:]}"}
    return json.loads(out.read_text())


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--base", help="the commit to compare with (default: the merge base with main)")
    parser.add_argument("--slowdown", type=int, default=0, help="make the candidate wait MS: proves the alert")
    parser.add_argument("--out", type=pathlib.Path, help="folder for report.md and report.json")
    parser.add_argument(
        "--calibrate", nargs="+", type=pathlib.Path, help="report.json of control runs: write the tolerances"
    )
    args = parser.parse_args()
    sys.stdout.reconfigure(encoding="utf-8")  # ty: ignore[missing-union-attribute]

    if args.calibrate:
        controls = [json.loads(path.read_text())["runs"] for path in args.calibrate]
        tolerance = json.loads(TOLERANCE.read_text())
        tolerance["loopback"] = calibrate(controls) | {"controls": len(controls)}
        TOLERANCE.write_text(json.dumps(tolerance, indent=2) + "\n", newline="\n")
        print(json.dumps(tolerance["loopback"]))
        return 0

    try:
        main_ref = git("rev-parse", "--verify", "-q", "origin/main")
    except subprocess.CalledProcessError:
        main_ref = "main"
    base = git("rev-parse", args.base or git("merge-base", "HEAD", main_ref))
    out = args.out or pathlib.Path(tempfile.mkdtemp(prefix="peerdrop-perf-"))
    out.mkdir(parents=True, exist_ok=True)
    target = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
    exe = ".exe" if os.name == "nt" else ""
    print(f"building the candidate and base {base[:12]}…", flush=True)
    control = same_build(base)  # The build itself can add a file under --out.
    candidate = build(ROOT, target, out / f"candidate{exe}")
    if control:
        baseline = candidate  # The same build inputs: a control run.
    else:
        with tempfile.TemporaryDirectory(prefix="peerdrop-base-") as folder:
            tree = pathlib.Path(folder, "tree")
            git("worktree", "add", "--detach", str(tree), base)
            try:
                # The base gets this checkout's benchmark, so both sides measure the same way.
                shutil.copy(ROOT / BENCH, tree / BENCH)
                baseline = build(tree, target, out / f"base{exe}", baseline=True)
            finally:
                git("worktree", "remove", "--force", str(tree))
    print("running base, candidate, base again…", flush=True)
    runs = [
        run(baseline, out / "base.json"),
        run(candidate, out / "candidate.json", args.slowdown),
        run(baseline, out / "base-again.json"),
    ]
    tolerance = json.loads(TOLERANCE.read_text())

    def measure_again():
        print("slower: base, candidate, base again once more…", flush=True)
        names = ("base-2", "candidate-2", "base-again-2")
        return [
            run(program, out / f"{name}.json", wait)
            for name, program, wait in zip(names, (baseline, candidate, baseline), (0, args.slowdown, 0))
        ]

    verdict, numbers, why = confirmed(judge(runs, tolerance), measure_again, tolerance)
    if control:
        why = [*why, "one build served as both sides, so only the machine or --slowdown can make them differ"]
        if verdict == "slower" and not args.slowdown:
            verdict = "noisy"
    text = report(verdict, numbers, why, runs, base, args.slowdown)
    (out / "report.md").write_text(text, encoding="utf-8", newline="\n")
    recorded = {"verdict": verdict, "base": base, "slowdown_ms": args.slowdown, "runs": runs}
    (out / "report.json").write_text(json.dumps(recorded, indent=1) + "\n", newline="\n")
    print(text, f"\nreport and samples: {out}", sep="")
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as file:
            file.write(text)
    if verdict in ("noisy", "incomplete") and os.environ.get("GITHUB_ACTIONS"):
        print(f"::warning title=Transfer speed {verdict}::{'; '.join(why)}")
    return 1 if verdict == "slower" else 0


if __name__ == "__main__":
    sys.exit(main())
