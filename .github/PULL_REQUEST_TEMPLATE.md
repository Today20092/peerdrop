## Change type

<!-- Mark all that apply -->
- [ ] `fix` — bug fix
- [ ] `feat` — new feature or capability
- [ ] `perf` — performance improvement or regression fix
- [ ] `protocol-rule` — wire spec, schema, fixture, or conformance change
- [ ] `repro-only` — draft PR with a minimal failing test, kit check, or benchmark for another contributor/agent to finish
- [ ] `docs/site` — documentation or website
- [ ] `chore/ci` — tooling, dependencies, or workflows

## Summary

- **Problem:**
- **Root cause (or hypothesis if `repro-only`):**
- **Fix (or minimal repro):**
- **Related issue(s):** <!-- e.g. Fixes #123 or Repro for #123 -->

## Proof and verification

<!-- List exact commands run and key pass/fail lines. For repro-only PRs, show the red failure output. -->

```sh
# Commands run
```

- **Protocol / conformance (`contract_blake3`, if touched):** <!-- paste 12+ char digest from kit.py / compatibility.py or N/A -->
- **Performance (`scripts/perf.py` verdict and summary, if touched):** <!-- quiet/slower + metrics or N/A -->
- **Runtime bug evidence (`peerdrop doctor` / `--trace-out`, if applicable):** <!-- sanitized summary or N/A -->

## Merge Danger

- **Door:** <!-- two-way (a revert undoes it) or one-way (published wire format, stored data, a release) and why -->
- **Blast radius:** <!-- who or what breaks if this is wrong, e.g. older peers, CLI JSON consumers, the site, or none -->

## Protocol and API checklist

<!-- For shared transfer changes, name the public interface, independent consumer or peer, evidence of compatibility and downstream issue. See ADR 0001. -->

<!-- Mark each item checked or write N/A -->
- [ ] Four-places rule satisfied: spec (`docs/protocol/peerdrop-v2.md`), schema (`docs/protocol/schema/peerdrop-v2.schema.json`), regenerated fixtures (`generate_v2.py` / `scenarios_v2.py`), and both Rust + Python peers updated (or N/A)
- [ ] `#[non_exhaustive]` match arms updated in `crates/peerdrop-cli/src/{reply,trace,transfer,doctor}.rs` and `crates/peerdrop-web/src/{host,lib}.rs` (or N/A)
- [ ] Version 1 (`/peerdrop/1`) compatibility preserved
- [ ] CLI JSON contract (`reason`, fields, exit codes in `peerdrop describe`) preserved or versioned per `docs/versioning.md`

## Handoff for finishing agent

<!-- Required for `repro-only` or partial draft PRs; leave N/A for complete PRs -->

- **Base commit SHA:**
- **Already proven:** <!-- failing test name / kit.py test_id / perf.py verdict -->
- **Remaining work to reach green:**
- **Skipped local checks left for CI (and why):**

## Privacy and security attestation

- [ ] No `pdt_...` tokens, `.secret` files, spoken codes, `~/.peerdrop` contents, real file/device names, or private IP addresses appear in the diff, commit history, or this PR body. Security vulnerabilities are reported privately via `SECURITY.md`, not in public PRs.
