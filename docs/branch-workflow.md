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
uv sync --frozen --project interop/python
pnpm --dir site install --frozen-lockfile
```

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

- **Required checks (`ci-ok` and `pr-title`):** PRs must pass `ci-ok` (the aggregate gate in [.github/workflows/check.yml](../.github/workflows/check.yml) covering `changes`, `secrets`, `check-linux`, `site`, plus `compatibility` on protocol PRs and `check-cross-os` on `main`, nightly, or PRs that already carry `full-ci` when `check.yml` starts) and `pr-title` ([.github/workflows/pr-title.yml](../.github/workflows/pr-title.yml)). Adding `full-ci` to an already-open PR starts [.github/workflows/full-ci.yml](../.github/workflows/full-ci.yml) separately so it does not cancel `check.yml`; wait for `full-ci` before merging (or rerun/push after labeling so `ci-ok` gates it). Separate advisory/release workflows cover transfer speed ([.github/workflows/speed.yml](../.github/workflows/speed.yml)), archive packaging ([.github/workflows/package.yml](../.github/workflows/package.yml)), and Cloudflare deployment on `main` ([.github/workflows/site.yml](../.github/workflows/site.yml)).
- **Local verification before pushing:** `.githooks/pre-push` runs fast hygiene checks (`secrets`, conflict markers, format, and lint — safe for `repro-only` draft PRs). Run focused tests plus `uv run --frozen --project interop/python scripts/check.py --changed`, and full `uv run --frozen --project interop/python scripts/check.py` before marking a complete PR ready. See [docs/agents/VERIFICATION.md](agents/VERIFICATION.md).

## 5. Merge policy and auto-merge

- **Squash-only into `main`:** every PR squash-merges using the Conventional Commit PR title.
- **Auto-merge (owner PRs):** owner-authored PRs that pass the required checks (`ci-ok` and `pr-title`) and do not hit a human gate may enable auto-merge.
- **Owner-gated PRs (never auto-merge):**
  - External fork PRs (including finished `repro-only` PRs) always wait for explicit owner review and merge.
  - Release PRs, version bumps, security/cryptography changes, and protocol breaking changes always wait for explicit owner approval. See [docs/agents/AUTOPILOT.md](agents/AUTOPILOT.md#7-human-gate-never-bypass).

## 6. Repository controls

Branch protection on `main` requires `ci-ok` and `pr-title` and keeps **Require branches to be up to date before merging (`strict`) OFF**. `main` runs full 3-OS CI on every push, so requiring serial rebases before every squash-merge creates unnecessary merge-queue churn on parallel PRs without catching bugs that post-merge CI misses.

## 7. Releases

Nothing is published to crates.io yet. Releases follow the [Registry release checklist](versioning.md#registry-release-checklist) and archive verification via [.github/workflows/package.yml](../.github/workflows/package.yml) (triggered on `v*` tags, `workflow_dispatch`, and archive/crate path changes, running `scripts/package.py --twice` and `scripts/peerdrop-clean-room.sh`).

## 8. Post-merge cleanup

After a PR merges into `main`:

```sh
git fetch --prune origin
git worktree remove ../peerdrop-<slug>
git branch -d <type>/<slug>
```

Confirm the remote branch is deleted and that `main` CI is green after merge.
