# Branch and Git Workflow

PeerDrop uses a **main-only** Git workflow: one long-lived branch (`main`), short-lived task branches in dedicated worktrees, Conventional Commit PR titles, and squash-only merges.

## 1. Start in a worktree

Keep `main` clean and do every task in a dedicated worktree branched from `origin/main`:

- **In T3 Code:** use `t3_worktree_handoff` (or launch a worktree thread targeting `origin/main`).
- **From a shell:**
  ```sh
  git fetch origin main
  git worktree add ../peerdrop-<slug> -b <type>/<slug> origin/main
  cd ../peerdrop-<slug>
  ```

Then configure hooks and dependencies once per worktree/clone:

```sh
git config core.hooksPath .githooks
sh .githooks/post-checkout
uv sync --frozen --project interop/python
pnpm --dir site install --frozen-lockfile
```

Worktrees may share build files: set one `CARGO_BUILD_BUILD_DIR` for all of them. Each checkout keeps its finished programs in its own `target/`. Don't share `CARGO_TARGET_DIR` between checks that run at the same time: its `debug/peerdrop` is whichever checkout built last.

`.githooks/post-checkout` writes an untracked `.cargo/config.toml`, so each checkout gets its own debug build of the workspace crates. Without it, one worktree's tests can pass with another's build. `git worktree add` runs the hook only when the checkout you start it from already has it, so the setup above runs it again, which is harmless. Release builds, such as the web page in the full check, are not covered: share neither directory for those.

Branch names use a short prefix matching the change (`fix/...`, `feat/...`, `docs/...`, `perf/...`, `test/...`, `chore/...`).

## 2. Commit, never stash

Save work-in-progress as commits on your task branch instead of `git stash`. Stashes are easy to lose across sessions and conflict when multiple agents or worktrees share a repo. Because PRs squash-merge into `main`, intermediate checkpoint commits stay cleanly contained on the branch.

## 3. Pull request titles and labels

Use [Conventional Commits](https://www.conventionalcommits.org/) for every PR title:

- `feat:`, `fix:`, `perf:`, `docs:`, `test:`, `refactor:`, `ci:`, `chore:` (optional scope, e.g. `fix(cli): ...`)
- Add `!` for breaking changes (e.g. `feat(cli)!: ...`)

Apply labels from [docs/agents/triage-labels.md](agents/triage-labels.md) as appropriate:

- `repro-only` — Draft PR with a deterministic red test, `kit.py` case, or `scripts/perf.py` report ready to finish
- `full-ci` — request the full cross-OS and extended CI matrix beyond path-filtered checks

## 4. CI gates

- **Required checks (`ci-ok` and `pr-title`):** PRs must pass `ci-ok` (the aggregate gate in [.github/workflows/check.yml](../.github/workflows/check.yml) covering `changes`, `secrets`, `site`, `lint`, the parallel Linux check jobs `check-rust`, `check-python`, `check-live`, `check-browser`, and `check-api`, plus parallel `compatibility-head`/`compatibility-base`/`compatibility` on protocol PRs and `check-cross-os` on `main`, nightly, or PRs that already carry `full-ci` when `check.yml` starts) and `pr-title` ([.github/workflows/pr-title.yml](../.github/workflows/pr-title.yml)). Draft PRs run only the cheap jobs (`changes`, `secrets`, `lint`, `site`) and fail `ci-ok` until marked ready for review (which triggers a fresh run via `ready_for_review`) or pushed to with the `full-ci` label. Adding `full-ci` to an already-open PR starts [.github/workflows/full-ci.yml](../.github/workflows/full-ci.yml) separately so it does not cancel `check.yml`; wait for `full-ci` before merging (or rerun/push after labeling so `ci-ok` gates it). On a PR opened with the label, `check.yml` runs these jobs itself and `full-ci.yml` skips them. Separate advisory/release workflows cover transfer speed ([.github/workflows/speed.yml](../.github/workflows/speed.yml), skipped on drafts without `full-ci`), route verification ([.github/workflows/routes.yml](../.github/workflows/routes.yml), skipped on drafts without `full-ci` and cancels superseded PR runs), archive packaging ([.github/workflows/package.yml](../.github/workflows/package.yml)), and Cloudflare deployment on `main` ([.github/workflows/site.yml](../.github/workflows/site.yml)).
- **Local verification before pushing:** `.githooks/pre-push` runs fast hygiene checks (`secrets`, conflict markers, format, and lint — safe for `repro-only` draft PRs). Run focused tests plus `uv run --frozen --project interop/python scripts/check.py --changed`, and full `uv run --frozen --project interop/python scripts/check.py` before marking a complete PR ready. See [docs/agents/VERIFICATION.md](agents/VERIFICATION.md).

## 5. Merge policy and auto-merge

- **Squash-only into `main`:** every PR squash-merges using the Conventional Commit PR title.
- **Who merges:** [Review and merge](agents/AUTOPILOT.md#review-and-merge) says when an agent merges a pull request, when it may turn on auto-merge, and what only the owner does.

## 6. Repository controls

Branch protection on `main` requires `ci-ok` and `pr-title` and keeps **Require branches to be up to date before merging (`strict`) OFF**. `main` runs full 3-OS CI on the newest push that changes more than `site/` or `brand/` (merges close together share one run), so requiring serial rebases before every squash-merge creates unnecessary merge-queue churn on parallel PRs without catching bugs that post-merge CI misses.

## 7. Releases

The [package workflow](../.github/workflows/package.yml) builds the command archives twice and tests them with `scripts/peerdrop-clean-room.sh`. It runs every night, and on a pull request that changes the packaging, a manifest or `Cargo.lock`. Start it by hand (`gh workflow run package.yml --ref BRANCH`) for other code that behaves differently per system. A `v*` tag publishes them on GitHub. Follow the [registry release checklist](versioning.md#registry-release-checklist) to publish the library and then the command on crates.io.

## 8. Post-merge cleanup

After a PR merges into `main`:

```sh
git fetch --prune origin
git worktree remove ../peerdrop-<slug>
git branch -d <type>/<slug>
```

Confirm the remote branch is deleted and that `main` CI is green after merge. If a newer merge replaced your waiting `check` run, yours says cancelled: look at the newer run, which includes your commit.
