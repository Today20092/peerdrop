# PeerDrop

An open protocol that sends files straight between two programs, with a Rust library, the `peerdrop` command, and a Python peer written from the specification alone.

## Upstream first

Apply [ADR 0001](docs/adr/0001-public-transfer-api.md) before scoping transfer work. Waft is the reference application. Give every app the same public API. Build shared behaviour here, verify it without Waft, release it and link the downstream adoption. Keep compatibility adapters outside native sessions and application preferences downstream.

## Where to go

| Job | Open |
| --- | --- |
| Send, fetch or receive files | `peerdrop skill`, which fits the installed version, or `crates/peerdrop-cli/skill/SKILL.md` |
| Build PeerDrop into another app | `skills/implement-peerdrop/SKILL.md` |
| Change or look up a rule on the wire | `docs/protocol/peerdrop-v2.md`, and `docs/protocol/schema/peerdrop-v2.schema.json` for fields and bounds |
| Add a check, a scenario or an adapter | `docs/protocol/conformance.md` |
| Make the compatibility reports again | `docs/protocol/compatibility/README.md` |
| Change what is stable, or promote an `x-` capability | `docs/versioning.md`, `docs/extensions.md` |
| Change a command | `crates/peerdrop-cli/src/`, its row in `FACTS` (`describe.rs`), then the guide in `docs/commands.md`. Its output follows `docs/adr/0002-command-output-for-agents.md` |
| Change the website | `site/README.md`. Its /docs pages are the repository's own Markdown, so edit those files |
| Find any other document, by purpose | `docs/README.md` |
| Choose a PR title or version, prepare a release PR or write release notes | `docs/versioning.md`, "Choose a version" and "Publish a release". Never auto-merge a release PR |
| Tell users about a change they can notice, in the same pull request | `site/README.md`, "What's new": one JSON file named by the pull request |
| Build and try the release archive, or the library from another project | `scripts/package.py`, `scripts/peerdrop-clean-room.sh` |
| Check a change for slowdowns | `python scripts/perf.py`, explained in `docs/benchmarks/perf.md` |
| Start or resume a performance and safety review | [Review prompt and test scope](docs/protocol/transfer-review-prompt.md) |
| See what is built and what waits | `docs/roadmap.md` |
| Try the command and its skill on agents | `docs/protocol/agent-trials.md` |
| Have a fresh agent build a peer from the documents | `docs/protocol/agent-build-trial.md` |
| Contribute a fix or finishable `repro-only` draft PR | `CONTRIBUTING.md`, `skills/contribute-peerdrop/SKILL.md` |
| Map a change kind to its local proof command and CI gate | `docs/agents/VERIFICATION.md` |
| Work in a worktree, branch, or PR (`ci-ok` gate) | `docs/branch-workflow.md` |
| Run parallel agents, review and merge a PR, or safely finish an external fork PR | `docs/agents/AUTOPILOT.md` |
| Triage GitHub issues, external PRs, and labels | `docs/agents/issue-tracker.md`, `docs/agents/triage-labels.md` |
| Look up canonical domain terms and ADR index | `GLOSSARY.md`, `docs/agents/domain.md` |
| Work on volunteer relays, spoken-code rendezvous, or decentralized discovery | `docs/protocol/extensions/rendezvous-review.md`, `docs/research-dht-rendezvous-2026-12-27.md`, `docs/research-volunteer-relays.md` |

## The check

```sh
git config core.hooksPath .githooks   # once per worktree: blocks leaked secrets and conflict markers
uv run --frozen --project interop/python scripts/check.py --changed  # fast check while iterating
uv run --frozen --project interop/python scripts/check.py            # full check before a PR; done when it prints PASSED
```

Work with single tests (such as `cargo nextest run -p peerdrop-cli NAME`) while iterating; see `docs/agents/VERIFICATION.md` for every change kind. For Python alone, run `uv run --project interop/python ruff format .`, `ruff check .`, and `ty check` (`ruff.toml` and `ty.toml` exclude `interop/clean-room`, which stays as its agent wrote it).

Transfer benchmarks and reviews default to generated files, temporary `PEERDROP_HOME` directories, and local peers; see [transfer-review-prompt.md](docs/protocol/transfer-review-prompt.md) for cross-machine runs and interruption handoffs.

## What the code does not tell you

- **A rule lives in four places:** the specification, the schema, the fixtures, and both implementations. Change them together. The JSON in `docs/protocol/fixtures/` comes from the Python scripts beside it: run those, and leave the JSON alone.
- **Version 1 is frozen.** What speaks it today has to keep working.
- **The Python peer is the second opinion.** Write it from the specification, not from the Rust code, or it proves nothing.
- **An experiment with cryptography or a new way to get access stays off by default** until several AI models from different companies have reviewed it, each on its own (#169). Spoken codes and pairing are two of them. No person outside the project has reviewed their cryptography: keep saying so.
- **Secrets:** `pdt_...` tokens, links that hold one, spoken codes, and what is in `~/.peerdrop`. Name such a file to a program and leave it unread. The program writes them with `peerdrop::owner_only`.
- **Diagnostics are an allowlist** (`crates/peerdrop-cli/src/trace.rs`): a value gets out only as a number, a flag or a word of this program. Add a fact there; never print text and scrub it.
- **Public types that may grow are `#[non_exhaustive]`** (see `docs/versioning.md`), so the matches on them in the command and the web page end in `_`, and the compiler no longer names those matches when you add a variant. Add it to them yourself: `reply.rs`, `trace.rs`, `transfer.rs` and `doctor.rs` in `peerdrop-cli`, and `host.rs` and `lib.rs` in `peerdrop-web`.
- **Output of the command is an interface.** A `reason`, a field or an exit code keeps its name.
