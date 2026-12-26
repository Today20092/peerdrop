# Local implementation directory

From the checkout root, run the following offline command.

```sh
uv run --frozen --project interop/python python interop/python/registry.py
uv run --frozen --project interop/python python interop/python/registry.py --table
```

The [directory builder](../../../interop/python/registry.py) reads six known report files. Use
`--reports FOLDER` to preview replacements. It writes version 1 JSON to stdout, with role
claims under [peerdrop-profiles/1](../conformance/profiles.md). It never publishes a badge.
The `pairs` and `bridges` lists remain empty until each has evidence of its own.

The second command renders the same rows in Markdown. The table shortens each revision
and contract digest to 12 characters. Use JSON for full identifiers and the IDs of manual
rules that still exist in the [matrix](../conformance/rules-v2.md). The count also includes
historical rules that have since been removed. Test dates come from the original report.

Read `reported` for the original kit verdict and `assessment` for its scope today.
`current_contract` compares the evidence with this checkout. A failed report stays failed.
A selected subset stays partial, even if every selected check passed. A null manual count
means the list is unknown. A missing or malformed report retains its slot as unknown.
Historical results need a fresh run. A current pass with a recovery summary that disagrees
with its crash checks is incomplete. A current automated pass may still need manual work.

The [tests](../../../interop/python/tests/test_registry.py) exercise a synthetic independent
review bound to the complete report, its manual checks and an exclusive expiry date.
Withdrawal invalidates it. No review is supplied by the command. A verified role would
cover only the named build, contract, role and storage. Public review authority, expiration
policy and certification are still decisions for [#183](https://github.com/Today20092/peerdrop/issues/183).
