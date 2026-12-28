# Autopilot & Parallel Agents

Rules for running multiple coding agents safely in this repository, who reviews and merges a pull request, and the security-bounded playbook for picking up and finishing external contributor PRs.

## Parallel-agent isolation rules

1. **Isolated `PEERDROP_HOME`:** every CLI run, live test, and benchmark uses a fresh temporary directory (`PEERDROP_HOME="$(mktemp -d)"`). Never read, modify, or test against `~/.peerdrop`.
2. **Ephemeral ports and loopback:** bind port `0` and use `--local` or `--route-policy local_only` for automated runs so concurrent agents never collide on ports or leak packets off loopback/LAN.
3. **One git worktree per task:** keep each task on its own branch and worktree (`docs/branch-workflow.md`). Commit work-in-progress on the branch; never stash across concurrent sessions.
4. **`CARGO_TARGET_DIR` contention:** two concurrent Cargo commands in the same `target/` serialize on the build lock and spike memory/disk use. Either run Cargo builds sequentially or assign separate target directories only when disk headroom stays above 30 GiB free.
5. **Constrained worker limits (`dell-worker`):** on 8 GB hosts (4 cores, 256 GB SSD), check `free -h`, `df -h /`, and `uptime` before substantial builds. Defer new heavy jobs when available memory is below 3.5 GiB, free disk is below 30 GiB, or 5-minute CPU load is at or above 3. Prefer focused single tests (`cargo nextest run -p CRATE NAME`) and route parallel browsers, full cross-OS suites, or large release builds to a larger host (`dell-no` label). Prioritize lightweight verified tickets with `dell-ok`.
6. **Cleanup on exit:** terminate any background `peerdrop serve` or relay processes you started and remove temporary directories created during testing.

## Run many tickets from one chat

1. **One orchestrator.** One chat hands out the tickets. Before it starts a ticket, it looks for that ticket's number in the open pull requests and in the unsettled T3 Code chats, and leaves a ticket that somebody already has.
2. **Three pull requests in checks at a time.** The checks of one pull request take about 30 minutes, and GitHub queues the rest. Put small changes to documents together in one pull request.
3. **One Cargo build at a time on a machine** (rule 4 above). Start no build when the system disk has less than 30 GiB free.
4. **Remove a worktree and its branch** when its pull request is merged or closed.
5. **Leave out** a ticket labelled `needs-hardware`, a ticket that needs a person outside the project, and the paid agent trials of #167 until the owner says to run them.

## Review and merge

Decided by the owner on 27 December 2026. This section alone says who merges.

**An agent merges a pull request of this repository** when all of these hold:

1. The required checks (`ci-ok` and `pr-title`) pass on the head commit.
2. An agent that did not write the change has reviewed the head commit and posted its findings as a comment on the pull request. The review reads the diff and the code it touches, and looks for wrong results, security holes, data loss, failure under the expected load, risky logic without a test, slowdowns, and code that need not exist. An agent that has the `ponytail:ponytail-review` skill uses it. A push after the review needs the reviewer to look at the new commits.
3. Every "must fix" finding is fixed, and the reviewer has seen the fix. After 3 rounds, stop as in [the loop cap](#6-loop-cap-maximum-3-rounds).

Turn on auto-merge only when all three hold, and turn it off before you push again.

For a change to security or cryptography (token and authorization checks, path containment, the `trace.rs` allowlist, pairing, spoken codes, the relay list), and for a change to CI workflows, hooks, `scripts/check.py` or the rules in this file, the review comment also answers one question: what can a stranger now do, read or skip that they could not before?

**Only the owner** does the following. No agent merges them or turns on auto-merge for them:

- a pull request from a fork, or one that carries commits from a fork;
- a release, a tag, publishing, or a bump of PeerDrop's own version, alone or inside a larger pull request (the versions of the workspace crates in `Cargo.toml`, crates.io, `package.yml` releases);
- the freeze of version 2.0 (#45), and any change that makes a version 1 peer, or a version 2 peer released after the freeze, stop working;
- promoting an experiment ([extensions.md](../extensions.md)) or turning it on by default (`x-short-code`, `x-pake-pair`, `x-relay-list` and every other `x-` capability);
- a change to this list.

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
2. Run every required proof command for the touched areas from [VERIFICATION.md](VERIFICATION.md) (including `python scripts/check.py --changed`, full `python scripts/check.py`, `pnpm --dir site check` if docs/site changed, and `compatibility.py` + `compare.py` if protocol/conformance changed).
3. Update the PR summary / handoff notes with exact commands run, `contract_blake3` if touched, and pass results.

### 6. Loop cap (maximum 3 rounds)

Cap automated review-and-fix or CI-fix iterations at **3 rounds**. If checks or review still fail after round 3, stop iterating, summarize the exact failing step and blocker in a PR comment, and apply `ready-for-human`.

### 7. Hand back to the owner

A pull request from a fork is the owner's to review and merge ([Review and merge](#review-and-merge)). Apply `ready-for-human` and stop.
