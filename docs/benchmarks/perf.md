# Transfer speed in CI

See [QUIC window measurements](windows.md) for isolated transport tests and [release verification](release-verification.md) for the application and hardware evidence.

Every ready pull request (and any draft carrying `full-ci`) is compared with its base for speed: [`speed.yml`](../../.github/workflows/speed.yml) runs [`scripts/perf.py`](../../scripts/perf.py). The job fails only when the pull request is slower than the tolerance. Noisy and incomplete runs are reported apart, as a warning, and fail nothing.

## Run it on your computer

```sh
python scripts/perf.py                  # base: where this branch left main
python scripts/perf.py --base REV       # the job uses the pull request's base commit
```

It needs Rust and Python, takes a few minutes for the two optimised builds and about 30 seconds for the runs, and prints the report. `--out DIR` keeps `report.md`, `report.json` and each run's samples. It exits 1 when the candidate is slower.

## What it does

1. It builds the `ttfb` benchmark ([`ttfb.rs`](../../crates/peerdrop/benches/ttfb.rs)) twice in one target folder: from this checkout (the candidate) and from the base commit, in a temporary worktree. The base gets this checkout's `ttfb.rs`, so both sides measure the same way. An empty Cargo feature in the temporary base manifest separates the two versions of the PeerDrop library in the build cache. Both still share the compiled dependencies. A base from before `ttfb` existed does not build: the run is incomplete.

   A clean checkout uses the same binary for both sides if nothing changed, or if every changed file is one of these: Markdown at the root or under `docs/`, the site's document index (`site/src/data/docs.ts`) and its update notes (`site/src/data/updates/*.json`). This avoids comparing different builds of the same source on documentation changes such as [#310](https://github.com/Today20092/peerdrop/pull/310). The reason for that runner's speed difference remains unknown. The report says when one build served as both sides. Such a run is never `slower` without `--slowdown`: a program cannot be slower than itself, so the difference is `noisy`.

   For the documentation case, a build script or a quoted path ending in a changed file name in the benchmark crate's Rust source triggers two builds. So does a rename from another path. If a macro starts constructing document names, update `same_build` before relying on this control.
2. It runs base, candidate, base again on the same machine, one after another. Each runs `ttfb --perf`: two peers in one process over one kept connection, then
   - **small:** 20 warmups, then 40 transfers of 1 KiB;
   - **bulk:** 3 warmups, then 10 transfers of 32 MiB.
3. It compares two numbers:
   - **Small-file p95 startup:** the request until the receiver holds the first byte (the 38th of 40 sorted values). Higher is slower.
   - **Sustained useful bytes per second:** the median over the bulk transfers of the file size over the time from the first byte to the receipt (saved, synced and checked). Lower is slower.

## Verdicts

| Verdict | When | Job |
| --- | --- | --- |
| `slower` | The same metric is worse than both base runs by more than the tolerance in both rounds. Different slow metrics count as noise. Missing repeat samples make the comparison incomplete. | Fails |
| `noisy` | Not slower, and the two base runs differ by more than the tolerance, or the candidate's median bytes/s is slow while its own fastest trial is not, or its p95 start is late while its median start is not, or it was slower only in the first of two measurements, or one build served as both sides and differed from itself | Warning |
| `incomplete` | A side did not build, a run stopped, took more than 300 s, had a trial that timed out or failed, or is missing a case, samples or a usable number in one, or there is no tolerance for the network | Warning |
| `quiet` | None of these | Passes |

A slower candidate is reported as `slower` even when the base runs disagree: it is measured against the worse of them, and the noise is listed with it.

The report gives each run's two numbers, every raw sample, and the command that runs the same comparison again.

## Tolerances

[`perf-tolerance.json`](perf-tolerance.json) holds one entry per network. `python scripts/perf.py --calibrate FILE...` writes the `loopback` entry from control runs: for each number, the largest spread among the three runs of one control, plus half, rounded up to 5 %.

**Loopback only.** Today's tolerances come from four control runs on one PC, both peers in one process, so the packets never leave the machine: 110 % for p95 startup and 20 % for bytes per second. The controls are [`perf/control-1.json`](perf/) to `control-4.json` (`perf.py --base HEAD`: base and candidate are the same build).

- On that PC, p95 startup is about 25 ms in some runs and 40 ms in others, and once 67 ms. A startup slowdown smaller than about the base's own p95 is therefore not caught yet. Bytes per second is steadier.
- GitHub's runners are other machines. The base run made twice shows how noisy a runner is; if it is noisier than the tolerance, the run is `noisy`.
- **Real hardware is not measured yet.** `lan` and `wan` are empty until [#34](https://github.com/Today20092/peerdrop/issues/34) measures them; put their tolerances there, beside `loopback`. A run on another network finds no tolerance and is `incomplete`, never compared with loopback numbers.

## Proof

[`test_perf.py`](../../interop/python/tests/test_perf.py) judges recorded runs, not made-up ones:

- each control is `quiet`, and so are controls 3 and 4 under tolerances made from controls 1 and 2 alone;
- [`perf/slowdown.json`](perf/slowdown.json) is a run with `--slowdown 100`: the candidate waits 100 ms before the first byte and after each MiB (a benchmark-only delay, like the 500 ms one of `ttfb`'s own check). It is `slower` in both numbers, and its report has the raw samples and the command to run it again;
- a change to docs alone builds once and measures that build as both sides; a benchmark, source data, manifest, lockfile, fixture, rename out of the build, included doc, `build.rs`, or uncommitted or untracked file builds twice;
- one build that measures slower than itself is `noisy`, while the same samples from two builds, or with `--slowdown`, are `slower`;
- a timed-out trial or a missing build is `incomplete`, base runs that disagree are `noisy`, and a network without tolerances is not compared.

`cargo test --bench ttfb` checks that the delay lands where it should: before the first byte, and in the bulk phase after each MiB.

## Not verified

- The workflow on GitHub itself: it has only run on this PC (Windows), not on a runner.
- Real networks: see #34.
