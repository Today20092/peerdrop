# Contributing to PeerDrop

PeerDrop welcomes fixes, protocol improvements, benchmarks, and finishable bug reproductions from both human contributors and coding agents (Claude, Gemini, Codex, and others).

Start with [AGENTS.md](AGENTS.md) if you are a coding agent, or install [skills/contribute-peerdrop/SKILL.md](skills/contribute-peerdrop/SKILL.md) for a step-by-step contribution workflow.

## Where a change belongs

Follow [ADR 0001](docs/adr/0001-public-transfer-api.md). Propose shared transfer features here before an app ships them. Name the public interface and how an independent developer can verify it. Keep product choices in the consuming app.

## Quick start

### Prerequisites

- **Rust 1.92+** and a C compiler
- **`cargo-nextest`** (Rust test runner)
- **`uv`** (Python environment, Ruff, ty, pytest, and the verification kit)
- **Node 26+ and `pnpm`** (only needed for `site/` and docs builds)
- **WebAssembly + Chromium** (optional locally; required for browser tests and in CI): `rustup target add wasm32-unknown-unknown`, LLVM (`clang` and `llvm-ar`), and `uv run --frozen playwright install chromium` inside `interop/python`

### Set up a checkout or worktree

Work on a branch from `origin/main` in a dedicated worktree (see [docs/branch-workflow.md](docs/branch-workflow.md)), then enable hooks and sync dependencies:

```sh
git config core.hooksPath .githooks
uv sync --frozen --project interop/python
pnpm --dir site install --frozen-lockfile
```

### Run checks

Use focused tests while iterating, then run the check script before opening or updating a PR:

```sh
# Fast check covering only changed areas
uv run --frozen --project interop/python scripts/check.py --changed

# Full check: Rust + Python format, lint, types, tests, benchmarks, live v2 exchange, and web page
uv run --frozen --project interop/python scripts/check.py
```

If you changed `site/` or published Markdown docs (`docs/`, `skills/`, `SECURITY.md`), also run:

```sh
pnpm --dir site check
```

See [docs/agents/VERIFICATION.md](docs/agents/VERIFICATION.md) for the exact command per change kind.

## Two supported PR paths

### Path A: Full fix or feature PR

Use this when you can implement and prove the complete change:

1. Reproduce the bug or gap with a failing test, verification kit check, or benchmark first.
2. Implement the fix while keeping all protocol and API invariants below.
3. Prove the change passes with focused checks and `uv run --frozen --project interop/python scripts/check.py --changed` (or full `uv run --frozen --project interop/python scripts/check.py` before marking ready).
4. Open a PR with a Conventional Commit title and a completed [.github/PULL_REQUEST_TEMPLATE.md](.github/PULL_REQUEST_TEMPLATE.md).

### Path B: Finishable `repro-only` draft PR

If you found a real bug, interop mismatch, or slowdown and do not want to implement the full fix yet, open a **Draft PR** with `repro-only` marked in the PR template (maintainers apply the `repro-only` label for external contributors). A maintainer or another agent can pick it up and drive it to green.

A finishable `repro-only` PR contains at least one deterministic red artifact:

- A minimal failing Rust test (`crates/peerdrop/tests/` or `crates/peerdrop-cli/tests/cli.rs`) or Python test (`interop/python/tests/`)
- A failing `interop/python/kit.py` conformance case (added to `docs/protocol/fixtures/scenarios_v2.py` or `generate_v2.py` and regenerated)
- A `scripts/perf.py` report (`report.md` and `report.json`) with workload steps showing a confirmed `slower` verdict

Fill out the **Handoff for finishing agent** section of the PR template with the base commit SHA, exact failing command, what is proven, and what remains.

## Contribute a transfer measurement

Use two computers you control. Follow [the setup and command](docs/benchmarks/long-distance.md#measure-a-real-link) to write a single JSON file under `docs/benchmarks/links/`. It uses fresh homes and generated files. No result is uploaded. On a slow or shared connection, `--short` moves about 40 MiB, not 1.1 GiB. A round trip of 80 ms or more, a phone and a public relay are the most useful: nobody has measured the full set over them.

Review the file, leave its name and contents unchanged, and open a PR adding just that file. Mention a hard disk, phone or other relevant constraint in the PR without naming a person, device or network. Keep logs and links private. CI reads each result as data and checks its size, name, fields, values and workloads. Run the same check locally with `uv run --frozen --project interop/python pytest -q interop/python/tests/test_real_network.py`.

## Protocol and API invariants

- **Four-places rule:** A rule on the wire lives in four places: the specification ([docs/protocol/peerdrop-v2.md](docs/protocol/peerdrop-v2.md)), the JSON Schema ([docs/protocol/schema/peerdrop-v2.schema.json](docs/protocol/schema/peerdrop-v2.schema.json)), the fixture generators ([docs/protocol/fixtures/generate_v2.py](docs/protocol/fixtures/generate_v2.py) and [docs/protocol/fixtures/scenarios_v2.py](docs/protocol/fixtures/scenarios_v2.py) — run them to regenerate JSON; never edit generated `*-v2.json` by hand), and both implementations (Rust in `crates/peerdrop` and Python in `interop/python/peerdrop_py`). Write Python changes from the specification, not by translating Rust.
- **Version 1 is frozen:** Programs speaking `/peerdrop/1` must keep working. See [docs/protocol/peerdrop-v1.md](docs/protocol/peerdrop-v1.md) and [docs/versioning.md](docs/versioning.md).
- **`#[non_exhaustive]` match arms:** Public growing types in `peerdrop` are `#[non_exhaustive]`. Matches in the CLI and browser crates end in `_`, so the compiler will not warn when you add a variant. Update them yourself in `crates/peerdrop-cli/src/{reply,trace,transfer,doctor}.rs` and `crates/peerdrop-web/src/{host,lib}.rs`.
- **CLI JSON contract stability:** Command names, option names, JSON field names and types, `reason` codes, and exit codes are a public interface (`peerdrop describe` prints the contract). See [docs/versioning.md](docs/versioning.md#the-command-and-its-json).
- **Experiments stay opt-in:** New protocol extensions start with `x-` and stay off by default until promoted under [docs/extensions.md](docs/extensions.md). Spoken codes and pairing (`--experimental-code`) stay off by default until their last [security review](docs/extensions.md#promote-it).

## Privacy and security rules

- **Never commit or paste secrets.** Keep `pdt_...` tokens, `.secret` link files, spoken codes, real file or device names, private IP addresses, and anything from `~/.peerdrop` out of code, tests, diffs, issues, and PR bodies.
- **Use generated data and temp homes.** Tests and benchmarks use generated files, local loopback peers, and temporary `PEERDROP_HOME` directories.
- **Share only allowlisted diagnostics.** For runtime bug reports, attach `peerdrop doctor` output and `--trace-out trace.jsonl` (allowlist defined in `crates/peerdrop-cli/src/trace.rs`). Read [docs/report-a-bug.md](docs/report-a-bug.md) before posting. When sharing `kit.py` output, scrub local paths from `adapter`, `next_command`, and `peer_log`.
- **Report vulnerabilities privately.** Never post security flaws in public issues or PRs. Follow [SECURITY.md](SECURITY.md).

## Review the security

Anybody may review the security of PeerDrop. You need no permission and no invitation. The project cannot pay a reviewer, so AI models review each experiment that adds cryptography or a new way to get access, before it turns on by default ([the rule](docs/extensions.md#promote-it)). A review by a person is worth more, and is welcome at any time.

- **Where to start:** [what nobody outside the project has reviewed](SECURITY.md#what-nobody-outside-the-project-has-reviewed), the [evidence for spoken codes and pairing](docs/protocol/pairing-review-index.md) and the [reviews by AI models](docs/audits/2026-12-27-ai-security-reviews.md).
- **You found a flaw:** report it in private, as [SECURITY.md](SECURITY.md#report-a-vulnerability) says.
- **You found none, or the flaw is fixed:** open an issue or a pull request that names the commit you read, what you checked and what you left out. We add it to [`docs/audits/`](docs/audits/).

## Pull request titles

Use [Conventional Commits](https://www.conventionalcommits.org/) for PR titles because PRs squash-merge into `main`:

- `feat:` — new capability, command, or user-visible feature
- `fix:` — bug fix
- `perf:` — transfer speed, latency, or resource improvement
- `docs:` — documentation or website content
- `test:` — tests, fixtures, or `repro-only` draft PRs
- `refactor:` — code restructuring without behavior change
- `ci:` — GitHub Actions workflows or check scripts
- `chore:` — maintenance, dependencies, or tooling
- Add `!` after the type/scope for breaking changes (for example, `feat(cli)!: ...`)

## Related guides

- [docs/branch-workflow.md](docs/branch-workflow.md) — main-only Git workflow, worktrees, CI gates, and merge rules
- [docs/agents/VERIFICATION.md](docs/agents/VERIFICATION.md) — exact proof command per change kind
- [docs/versioning.md](docs/versioning.md) — versioning and compatibility guarantees
- [skills/contribute-peerdrop/SKILL.md](skills/contribute-peerdrop/SKILL.md) — agent skill for contributing fixes and `repro-only` PRs
- [GLOSSARY.md](GLOSSARY.md) — canonical PeerDrop domain terms
