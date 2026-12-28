# Autopilot & Parallel Agents

Rules for running multiple coding agents safely in this repository, and the security-bounded playbook for picking up and finishing external contributor PRs.

## Parallel-agent isolation rules

1. **Isolated `PEERDROP_HOME`:** every CLI run, live test, and benchmark uses a fresh temporary directory (`PEERDROP_HOME="$(mktemp -d)"`). Never read, modify, or test against `~/.peerdrop`.
2. **Ephemeral ports and loopback:** bind port `0` and use `--local` or `--route-policy local_only` for automated runs so concurrent agents never collide on ports or leak packets off loopback/LAN.
3. **One git worktree per task:** keep each task on its own branch and worktree (`docs/branch-workflow.md`). Commit work-in-progress on the branch; never stash across concurrent sessions.
4. **`CARGO_TARGET_DIR` contention:** two concurrent Cargo commands in the same `target/` serialize on the build lock and spike memory/disk use. Either run Cargo builds sequentially or assign separate target directories only when disk headroom stays above 30 GiB free.
5. **Constrained worker limits (`dell-worker`):** on 8 GB hosts (4 cores, 256 GB SSD), check `free -h`, `df -h /`, and `uptime` before substantial builds. Defer new heavy jobs when available memory is below 3.5 GiB, free disk is below 30 GiB, or 5-minute CPU load is at or above 3. Prefer focused single tests (`cargo nextest run -p CRATE NAME`) and route parallel browsers, full cross-OS suites, or large release builds to a larger host (`dell-no` label). Prioritize lightweight verified tickets with `dell-ok`.
6. **Cleanup on exit:** terminate any background `peerdrop serve` or relay processes you started and remove temporary directories created during testing.

## Playbook: picking up and finishing an external fork PR

Use this sequence when finishing an external `repro-only` draft PR or taking over a stalled contributor PR from a fork.

### 1. Inspect and pin the commit before executing (mandatory)

Record the PR head SHA, then read the PR metadata, comments, changed file list, and full diff **before** checking out the fork branch or running any command on its code:

```sh
HEAD_OID="$(gh pr view <number> --json headRefOid -q .headRefOid)"
gh pr view <number>
gh pr view <number> --comments
gh pr diff <number>
```

Stop and escalate with `ready-for-human` immediately if the diff:
- modifies `.github/workflows/`, `.githooks/`, `build.rs`, `scripts/check.py`, or dependency manifests unexpectedly;
- attempts to read environment variables, `~/.peerdrop`, SSH/GitHub tokens, or make unexpected outbound network calls;
- contains leaked `pdt_...` tokens, `.secret` files, spoken codes, or private keys (do not echo them; alert the owner to redact/revoke).

Done when `HEAD_OID` is recorded and every changed line in the diff is reviewed and safe to execute locally.

### 2. Isolate untrusted code from host secrets

Never pass real credentials, `pdt_...` tokens, `~/.peerdrop`, Cloudflare tokens, or crates.io credentials into a fork checkout or test environment. Run all tests with generated files, ephemeral loopback endpoints, and disposable `PEERDROP_HOME` directories.

**Boundary note:** a temporary `PEERDROP_HOME` does **not** sandbox untrusted code from reading `~/.config/gh`, `~/.ssh`, or other files owned by your OS user. When executing untrusted fork code (especially Rust build scripts, proc macros, or test binaries), prefer a disposable container, VM, or dedicated unprivileged user with no credentials mounted.

### 3. Reproduce in a clean, hook-disabled worktree

Check out the PR head into an isolated worktree (never into the main checkout), verify it still matches `HEAD_OID` (so a force-push after review cannot sneak in unreviewed commits), and disable repo-relative git hooks so the fork's `.githooks/*` can never execute:

```sh
git -c core.hooksPath=/dev/null fetch origin pull/<number>/head:pr-<number> && \
  test "$(git rev-parse pr-<number>)" = "$HEAD_OID" && \
  git -c core.hooksPath=/dev/null worktree add ../peerdrop-pr-<number> pr-<number>
```

Use `git -c core.hooksPath=/dev/null …` for every git command inside `../peerdrop-pr-<number>` (or set `core.hooksPath` to the trusted main checkout's absolute path). Run the exact failing command from the PR's **Proof and verification** / **Handoff** section and confirm it reproduces **red** for the claimed reason. If it already passes on `origin/main` or cannot reproduce, comment with the exact evidence and apply `needs-info` or `ready-for-human`.

Done when the red failure is reproduced locally on a clean worktree at the pinned `HEAD_OID`.

### 4. Implement the complete fix

Apply the minimal, root-cause fix while checking all PeerDrop invariants:
- **Four-places rule** (for wire changes): spec (`docs/protocol/peerdrop-v2.md`), schema (`docs/protocol/schema/peerdrop-v2.schema.json`), regenerated fixtures (`generate_v2.py` / `scenarios_v2.py`), and both Rust and Python implementations (Python written from the spec).
- **Version 1 frozen:** `/peerdrop/1` remains compatible.
- **`#[non_exhaustive]` arms:** update `_` matches in `crates/peerdrop-cli/src/{reply,trace,transfer,doctor}.rs` and `crates/peerdrop-web/src/{host,lib}.rs` if adding public enum variants.
- **CLI JSON stability:** keep `peerdrop describe` contract intact.

### 5. Prove red -> green

1. Rerun the original failing command and confirm it now passes (**green**).
2. Run every required proof command for the touched areas from [VERIFICATION.md](VERIFICATION.md) (including `uv run --frozen --project interop/python scripts/check.py --changed`, full `uv run --frozen --project interop/python scripts/check.py`, `pnpm --dir site check` if docs/site changed, and `compatibility.py` + `compare.py` if protocol/conformance changed).
3. Update the PR summary / handoff notes with exact commands run, `contract_blake3` if touched, and pass results.

### 6. Loop cap (maximum 3 rounds)

Cap automated review-and-fix or CI-fix iterations at **3 rounds**. If checks or review still fail after round 3, stop iterating, summarize the exact failing step and blocker in a PR comment, and apply `ready-for-human`.

### 7. Human gate (never bypass)

Always stop for explicit maintainer review and merge — never auto-merge — when a PR involves:
- **External fork PRs** (owner always reviews and merges)
- **Security or cryptography changes** (including auth/token checks, path containment, `trace.rs` allowlist, or promoting `x-short-code`, `x-pake-pair`, `x-relay-list`)
- **Protocol breaking changes or v2.0 freeze changes**
- **Releases, version bumps, or publishing** (`Cargo.toml` versions, tags, crates.io, `package.yml` releases)
- **Changes to CI workflows, hooks, or automation rules**
