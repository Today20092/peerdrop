# Issue tracker: GitHub

Issues, roadmap tracks, and contributor PR requests for `Today20092/peerdrop` live on GitHub. Use the `gh` CLI for all operations.

## Route shared transfer work

Use [ADR 0001](../adr/0001-public-transfer-api.md). Record the public interface, independent proof and downstream issue. Distinguish native wire changes from SDK behaviour and compatibility adapters. Link the release back to the consuming app. Return product-only requests to that app.

## Conventions

- **Confirm the target repo first:** before the first write of a session (especially from a fork), verify `gh repo view --json nameWithOwner` returns `Today20092/peerdrop` (or pass `-R Today20092/peerdrop`).
- **Create an issue:** `gh issue create -R Today20092/peerdrop --title "..." --body "..."` (use a heredoc or `--body-file -` for multi-line bodies; use `--label` per [triage-labels.md](triage-labels.md)).
- **Read an issue:** `gh issue view <number> --json number,title,body,labels,comments`.
- **List open issues:** `gh issue list --state open --json number,title,labels,assignees --jq '[.[] | {number, title, labels: [.labels[].name], assignees: [.assignees[].login]}]'` (add `--label ready-for-agent`, etc.).
- **Sub-issues:** link a child ticket to a tracking parent (`#1`–`#7` in [docs/roadmap.md](../roadmap.md)) with `gh issue create --parent <parent> ...` or `gh issue edit <parent> --add-sub-issue <child>` (`gh` 2.94+). On older `gh`: `gh api --method POST repos/Today20092/peerdrop/issues/<parent>/sub_issues -F sub_issue_id=<child-db-id>` (numeric database `id` from `gh api repos/Today20092/peerdrop/issues/<n> --jq .id`). Fallback: `Part of #<parent>` at the top of the child body.
- **Native issue dependencies (blocking):** add a dependency with `gh issue create --blocked-by <n>,<n> ...` or `gh issue edit <child> --add-blocked-by <blocker>` (`gh` 2.94+). On older `gh`: `gh api --method POST repos/Today20092/peerdrop/issues/<child>/dependencies/blocked_by -F issue_id=<blocker-db-id>` (numeric database `id`, not `#number` or `node_id`). Fallback: `Blocked by: #<n>` at the top of the child body. A ticket is unblocked when every blocker is closed.
- **Count open blockers:** `gh api repos/Today20092/peerdrop/issues/<n> --jq .issue_dependencies_summary.blocked_by` (`0` means startable).
- **Comment on an issue:** `gh issue comment <number> --body "..."`
- **Apply or remove labels:** `gh issue edit <number> --add-label "..."` / `--remove-label "..."`
- **Close an issue:** comment first with `gh issue comment <number> --body "..."`, then `gh issue close <number>`.

## Pull requests as a triage surface

**PRs as a request surface: yes.**

External contributors and agents may open either full PRs or finishable `repro-only` draft PRs directly against `Today20092/peerdrop`. Triage them with the same labels in [triage-labels.md](triage-labels.md) and follow the untrusted-fork safety rules in [AUTOPILOT.md](AUTOPILOT.md) before running any code.

- **List external open PRs for triage:**
  ```sh
  gh api --paginate 'repos/Today20092/peerdrop/pulls?state=open' \
    --jq '.[] | select(.author_association | IN("OWNER","MEMBER","COLLABORATOR") | not) | {number, title, draft, author: .user.login, author_association, labels: [.labels[].name]}'
  ```
- **List `repro-only` draft PRs ready to finish:**
  ```sh
  gh pr list --state open --draft --label repro-only --json number,title,author,headRefName,updatedAt
  ```
- **Inspect a PR before checking out or executing anything:**
  ```sh
  gh pr view <number>
  gh pr view <number> --comments
  gh pr diff <number>
  ```
- **Comment, label, or close a PR:** `gh pr comment <number> --body "..."`, `gh pr edit <number> --add-label "..." --remove-label "..."`, `gh pr close <number>`.

GitHub shares one number space for issues and PRs. To resolve a bare `#N`, try `gh pr view N` and fall back to `gh issue view N`.

## Privacy reminder

Never paste `pdt_...` tokens, `.secret` files, spoken codes, `~/.peerdrop` contents, real filenames, or private IP addresses into GitHub issues, PR comments, or labels. Security flaws stay off the public tracker; use [SECURITY.md](../../SECURITY.md).
