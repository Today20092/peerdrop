# Triage Labels

Maps canonical triage roles and PeerDrop-specific workflow labels used on GitHub issues and pull requests in `Today20092/peerdrop`.

## Canonical triage roles

| Canonical role | Label in this tracker | Meaning |
| --- | --- | --- |
| `needs-triage` | `needs-triage` | New issue or external PR not yet classified or routed |
| `needs-info` | `needs-info` | Blocked on reporter for commit SHA, `peerdrop doctor`, `--trace-out`, `contract_blake3`, or steps |
| `ready-for-agent` | `ready-for-agent` | Scoped, verifiable, and safe for an agent (or `dell-worker`) to implement |
| `ready-for-human` | `ready-for-human` (or `human-review`) | Requires the owner: a decision, or one of the owner-only changes in [Review and merge](AUTOPILOT.md#review-and-merge) |
| `wontfix` | `wontfix` | Out of scope or declined; close with a comment stating why |

## PeerDrop-specific labels

| Label | Applies to | Meaning |
| --- | --- | --- |
| `repro-only` | Draft PRs | Contains a minimal failing test, `kit.py` conformance case, or `scripts/perf.py` slowdown ready for a maintainer or finishing agent to drive to green |
| `full-ci` | PRs | Opts the PR into the full cross-OS and extended CI checks beyond path-filtered runs |
| `needs-hardware` | Issues / PRs | Requires physical hardware, two real machines on LAN/WAN/NAT, mobile devices, or packet capture (matches the `Hardware` gate in [docs/roadmap.md](../roadmap.md)) |
| `in-review` | Issues / PRs | Implementation and proof complete; awaiting code, spec, or maintainer review |
| `planned` | Issues | Accepted onto the roadmap ([docs/roadmap.md](../roadmap.md)), waiting on blockers or prioritization |
| `post-v2` | Issues / PRs | Experiment or optional extension outside the v2.0 release gate ([docs/extensions.md](../extensions.md)) |

## Worker routing hints (optional)

When running automated local workers (see [AUTOPILOT.md](AUTOPILOT.md)), `dell-ok` prioritizes lightweight `ready-for-agent` tickets for constrained hosts and `dell-no` routes heavy builds, browser suites, or multi-device tasks to a larger machine.
