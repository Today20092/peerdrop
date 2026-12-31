# How to read the implementation directory

Search the [dashboard](dashboard.md) by program, platform, feature or role. Each result
links to the report behind it. Check the date and build before relying on a label.

Run the [directory builder](../../../interop/python/registry.py) from the checkout root.
It reads the reports offline. The JSON feed and Markdown use the same records in the same order.
Both accept `--search` with a case-insensitive substring, including a version, build hash,
role, feature, platform or assessment. Search matches whole records, including limitations.

```sh
uv run --frozen --project interop/python python interop/python/registry.py
uv run --frozen --project interop/python python interop/python/registry.py --table --badges docs/protocol/compatibility/badges > docs/protocol/compatibility/dashboard.md
uv run --frozen --project interop/python python interop/python/registry.py --search Windows --table
uv run --frozen --project interop/python python interop/python/registry.py --pair candidate.json --search rust-to-python
```

Markdown links are relative to this directory. JSON keeps full revisions and hashes.
Regenerate the dashboard when reports or the contract change. The registry test compares
it with the builder's output. Only checked-in reports without private review notes go into
this page. A result for a particular role or pair grants no general certification.

## Show a badge

`--badges FOLDER` writes one SVG for each readable report, named after the role or the pair's
digest. Each names the program, its version, the assessment and the test date, so it stays true
when a later build has another result. Link it to the report, not to this project's home page.

```md
[![peerdrop-cli 0.3.0: manual-pending](badges/peerdrop-cli.svg)](peerdrop-cli.json)
```

Only `verified-role` and `reproduced-pair` are green. Every partial, stale, expired, withdrawn or
self-reported result is grey, and a failed one is red. Write the badges again with the dashboard.

## Read the version 2 feed

| Collection | Source and limits |
| --- | --- |
| `libraries` | What an app can build on today, with an example each. `platforms` names where a [package check](../../bindings/packages.md) or the test suite ran, not every system that may work. |
| `roles` | Six [kit reports](README.md). The two clean-room roles failed. Both browser storage modes ran subsets. A download handoff cannot establish durable storage. The Python and CLI passes still need their manual checks. |
| `pairs` | [Linux](../../audits/2026-12-26-pair.json) and [Windows](../../audits/2026-12-26-pair-windows.json) file exchanges, then the six Windows cases with the [released](pairs/2026-12-27-v0.1.0-windows.json) and [development](pairs/2026-12-27-windows.json) commands. Version 1 omitted test dates and package versions, so these remain unknown. |
| `local_programs` | Unchanged-app upgrade and rollback trials against the oldest supported, previous and current local CLI releases ([local-programs.md](local-programs.md)). Records app build, interface version and draft status, program builds, adapter version where applicable, wire version, contract digest, direction and separate `pass`, `unsupported`, `skipped` and `fail` counts. |
| `bridges` | [Pinned external applications](bridges/targets.json), with named versions, directions, paths and protocols. The [loopback trials](bridges.md) ran on one machine. |
| `capabilities` | Stable names and requirements from the [draft profiles](../conformance/profiles.json) plus [experiment status](../../extensions.md). A role's advertised names, a pair's negotiated names and evidence of behavior are different claims. |
| `policies` | [Version and compatibility policy](../../versioning.md), [extension decisions](../../extensions.md), [reserved names](../fixtures/experiments-v2.json), local review and the [current performance method](../../benchmarks/perf.md). The wider [measurement work](https://github.com/Today20092/peerdrop/issues/180) remains separate. |

Read `reported` for the original verdict and `assessment` for what the report establishes today.
`sides` describes the named role's initiator and acceptor scope. The role platform comes from
the test environment. The [repository license](../../../README.md#licence) covers the code here.
The reports do not establish third-party maintainers, kit source revisions or wider platform
support. See [application examples](../../bindings/application.md) and the
[application integration issue](https://github.com/Today20092/peerdrop/issues/167).

Missing or malformed files stay unknown. A null manual count means unknown. The count includes
historical rules, while the ID list only shows rules still in this kit. A partial report stays
partial even when every selected check passed. A current role pass must agree with the kit's
check list, sections, recovery summary, rules and manual work. Look for `manual-pending` or
`automated-only` before relying on it. A complete current pair starts as `self-reported`.

## Submit and review locally

1. Keep a clean checkout and identify each build. For example, save a [pair run](pairs.md)
   as `candidate.json` and use the fourth command above. Repeat `--pair` in chronological
   order to append more runs. Local inputs appear by digest so personal paths stay private.
   For a replacement role set, pass `--reports FOLDER` with the six standard filenames.
   This also excludes the built-in pair history. Keep other implementations separate until
   their names, roles and evidence have been reviewed and added to the builder.
2. A reviewer independent of the submitter reruns the same builds, kit, contract and scope.
   Check all manual rules for a role or every job for a pair. Keep the original report,
   independent output, reviewer identity and reasons together outside the public feed.
   The builder cannot authenticate a reviewer or prove independence.
3. Pass `--reviews reviews.json` to apply local decisions. Replace both placeholders below
   with the same full `report_blake3` from the feed. It hashes the parsed report as compact
   sorted-key Python JSON. Use sorted job IDs for a pair or sorted manual rule IDs for a role.
   Choose an explicit exclusive expiry date. This example is a template only.

```json
{
  "REPORT_DIGEST": {
    "report_blake3": "REPORT_DIGEST",
    "independent": true,
    "expires": "2027-01-01",
    "checked": ["python-to-rust", "python-to-rust-refuse", "rust-to-python", "rust-to-python-cancel", "rust-to-python-folder", "rust-to-python-refuse"]
  }
}
```

A matching review can yield `verified-role` or `reproduced-pair` only for its own scope.
Both source revisions are required for independent pair credit. On the expiry date it
becomes `expired`. Set `"withdrawn": true` on that record to withdraw it immediately.
Preserve the original evidence and submit a corrected report under a new digest. For a
dispute, ask another independent reviewer to reproduce the affected checks and record
their decision before replacing a withdrawal. No review is shipped with this directory.

For an extension proposal, give the problem, proposed `x-` name, dependencies, default-off
behavior, fallback, measurements, independent implementation, negative tests and review
links. The [proposal form](https://github.com/Today20092/peerdrop/issues/new?template=extension.yml) asks for each. Follow the [promotion checklist](../../extensions.md#promote-it) and record the decision
in the pull request and in the [decision history](../../extensions.md#decisions). A stable name needs its own negotiation. Public certification and
independent review remain open in [#183](https://github.com/Today20092/peerdrop/issues/183).
