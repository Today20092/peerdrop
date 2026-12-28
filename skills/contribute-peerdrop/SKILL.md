---
name: contribute-peerdrop
description: Contribute bug fixes, protocol changes, benchmarks, or finishable repro-only draft PRs to Today20092/peerdrop. Use when an external agent or contributor hits a PeerDrop bug, spec mismatch, or performance regression and needs to collect safe evidence, write a minimal failing repro or complete fix, run verification, and open a PR.
---

# Contribute to PeerDrop

Turn a PeerDrop failure, interop mismatch, or slowdown into either a clean issue, a finishable `repro-only` draft PR, or a complete fix PR.

## Pointers

- Repo rules and layout: [CONTRIBUTING.md](../../CONTRIBUTING.md), [AGENTS.md](../../AGENTS.md)
- Exact verification commands per change kind: [docs/agents/VERIFICATION.md](../../docs/agents/VERIFICATION.md)
- Branch, worktree, and PR rules: [docs/branch-workflow.md](../../docs/branch-workflow.md)
- Domain terms: [GLOSSARY.md](../../GLOSSARY.md)
- Private security reporting: [SECURITY.md](../../SECURITY.md)

## 1. Choose the submission path

Take the first row that fits:

| Situation | Submit |
| --- | --- |
| Security flaw, path traversal, auth bypass, or secret leak | Private report per [SECURITY.md](../../SECURITY.md); stop and file nothing public |
| Runtime symptom only (no minimal automated test yet) | Issue using `.github/ISSUE_TEMPLATE/bug.yml`, `perf.yml`, or `spec.yml` |
| You can write a deterministic failing test, `kit.py` case, or `perf.py` slowdown, without fixing it yet | Draft PR labeled `repro-only` |
| You can implement the fix and pass every required check | Full fix or feature PR |

Done when the submission path and target issue or branch are chosen.

## 2. Capture safe evidence

Use generated files, temporary `PEERDROP_HOME` directories, and local loopback peers. Keep `pdt_...` tokens, `.secret` link files, spoken codes, `~/.peerdrop`, real file or device names, and private IP addresses out of every artifact, commit, and message.

- **Runtime transfer or CLI bug:** run `peerdrop doctor`, and rerun the command with `--trace-out trace.jsonl` (allowlist-only; see [docs/report-a-bug.md](../../docs/report-a-bug.md)).
- **Protocol or interop bug:** run `uv run --project interop/python python interop/python/kit.py --role ROLE --only TEST_ID --report report.json -- ADAPTER`. Record `contract_blake3`, `test_id`, `spec_section`, `expected`, and `actual`. Strip local machine paths from `adapter`, `next_command`, and `peer_log` before sharing.
- **Performance regression:** run `python scripts/perf.py --base REV --out DIR` and keep `report.md` and `report.json`.

Done when the evidence reproduces the problem and contains zero secrets or private paths.

## 3. Implement the repro or fix

Work on a branch from `origin/main` in a dedicated worktree:

```sh
git config core.hooksPath .githooks
uv sync --frozen --project interop/python
```

### For a `repro-only` draft PR

Add the smallest deterministic failing check:

- Rust library or CLI: add a failing test in `crates/peerdrop/tests/` or `crates/peerdrop-cli/tests/cli.rs` and run `cargo nextest run --locked -p CRATE TEST_NAME`.
- Python peer: add a failing test in `interop/python/tests/` and run `uv run --frozen --project interop/python pytest ...`.
- Wire rule or interop: add a case in `docs/protocol/fixtures/generate_v2.py` or `scenarios_v2.py`, regenerate JSON with `uv run docs/protocol/fixtures/<script>.py`, add the rule link in `docs/protocol/conformance/rules-v2.json` if needed, and confirm `kit.py --only TEST_ID` fails on the affected peer.
- Performance: attach the `scripts/perf.py` report showing `slower` or add a minimal benchmark reproducing the regression.

Confirm the new check fails for the exact expected reason (**red**).

### For a full fix or feature PR

Apply the fix and check all four PeerDrop invariants:

1. **Four-places rule (wire changes):** update `docs/protocol/peerdrop-v2.md`, `docs/protocol/schema/peerdrop-v2.schema.json`, the fixture generators (`generate_v2.py` / `scenarios_v2.py`, regenerated — leave generated JSON unedited by hand), and both implementations (`crates/peerdrop` and `interop/python/peerdrop_py` written from the spec).
2. **Version 1 frozen:** keep `/peerdrop/1` peers and `crates/peerdrop/tests/scenarios.rs` passing.
3. **`#[non_exhaustive]` arms:** if you add a variant to a public enum in `peerdrop`, update the `_` matches in `crates/peerdrop-cli/src/{reply,trace,transfer,doctor}.rs` and `crates/peerdrop-web/src/{host,lib}.rs`.
4. **CLI JSON stability:** keep command names, flags, field names/types, `reason` codes, and exit codes stable (`peerdrop describe`). Keep experiments behind `x-` capabilities and opt-in flags.

Confirm the repro now passes (**green**).

Done when the red test exists (for `repro-only`) or the red test turns green with all invariants intact (for a full fix).

## 4. Verify

Run the commands mapped to your change kind in [docs/agents/VERIFICATION.md](../../docs/agents/VERIFICATION.md):

1. Run your focused test(s) first.
2. Run `uv run --frozen --project interop/python scripts/check.py --changed` (fast local check) or `uv run --frozen --project interop/python scripts/check.py` (full check before marking a complete PR ready).
3. If you touched `site/`, `docs/`, `skills/`, or `SECURITY.md`, run `pnpm --dir site check`.
4. If you touched protocol rules, fixtures, or conformance, compare reports with `interop/python/compatibility.py` and `interop/python/compare.py` and record `contract_blake3`.

Done when every required check passes (or, for `repro-only`, only the intentional red repro fails and formatting/linting pass).

## 5. Open the PR with complete handoff metadata

1. Commit with a Conventional Commit message (`fix:`, `feat:`, `perf:`, `test:`, `docs:`, `refactor:`, `ci:`, `chore:`, `!` for breaking).
2. Open the PR using [.github/PULL_REQUEST_TEMPLATE.md](../../.github/PULL_REQUEST_TEMPLATE.md):
   - For `repro-only`: open as a **Draft PR**, check `repro-only` in the PR template (a maintainer applies the `repro-only` label for external contributors without triage permission), and fill out **Handoff for finishing agent** (base commit SHA, exact failing command, what is proven, what remains, skipped local checks).
   - For a full fix: include exact commands run, pass output, `contract_blake3` / `perf.py` summary if relevant, and completed protocol/API checkboxes.
3. Check the **Privacy and security attestation** box after inspecting `git diff` for stray secrets or paths.

Done when the PR is open with passing hygiene checks, a clean diff, and enough proof for a maintainer or finishing agent to act without guesswork.
