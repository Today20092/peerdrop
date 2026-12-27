# Reproduce the Rust and Python pair matrix

Run from a clean checkout. The [runner](../../../interop/python/pair_matrix.py) uses generated
data, fresh temporary homes and loopback invitations without relays. It never needs a user
invitation. Each push has its own 45-second timeout. Use the executable path for your build.
If several checkouts share a Cargo target directory, build the command in a fresh directory
with `--target-dir target` before naming a revision. Another checkout can replace the
executable. The runner rechecks its digest after each case and discards the report if
it changes. Only the builder can confirm the source commit.

```sh
cargo build --locked -p peerdrop-cli
uv run --frozen --project interop/python python interop/python/pair_matrix.py --peer target/debug/peerdrop --rust-revision "$(git rev-parse HEAD)" > candidate.json
uv run --frozen --project interop/python pytest -q interop/python/tests/test_pair_matrix.py interop/python/tests/test_app_contract.py interop/python/tests/test_compare.py interop/python/tests/test_registry.py interop/python/tests/test_compatibility.py
```

Set `PEERDROP_CLI` for pytest when the executable is outside the default target directory.
Without a build, pytest skips the live cases. Pass the Rust revision only when you know
the binary came from that commit. The BLAKE3 digest identifies the executable even if the
revision or version is unknown. The Python digest covers the peer sources, word list,
project metadata and lockfile. A local edit to these inputs leaves its revision unknown.
The report records the UTC date, build identities, OS, binding, network, storage, protocol,
[profile](../conformance/profiles.md), kit and contract once for all its cells.

## What a pass covers

| Matrix 2 cell | Observation at the receiver | Result at the sender |
| --- | --- | --- |
| `python-to-rust`, `rust-to-python` | Same generated 4 KiB file and digest | One saved receipt |
| `python-to-rust-refuse`, `rust-to-python-refuse` | Decline the exact offer, no published files | `user_declined` |
| `rust-to-python-cancel` | Hold the exact offer unanswered, no published files | CLI cancels while consent is pending and reports `cancelled` |
| `rust-to-python-folder` | Same tree, including an empty file and empty directory | All three items saved |

Each cell records negotiated capabilities. Negotiating a feature alone cannot demonstrate
its behavior. The Rust `agent-cli` and Python `full-peer` roles here describe the participants.
[Role reports](README.md) have their own verdicts. The [Windows sample](pairs/2026-12-27-windows.json)
passed all six jobs. Matrix 1 covered just the first two jobs.

A complete pass exits 0. A failure or a single-cell run exits 1. Run the cell's `rerun`
command with the matching binary at the documented path. For example, this control loses a
receipt despite matched bytes. The first command simulates the failure, the second reruns
that job against real peers and leaves all other cells skipped.

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_pair_matrix.py::test_one_bad_adapter_result_fails_only_that_job
uv run --frozen --project interop/python python interop/python/pair_matrix.py --peer target/debug/peerdrop --only rust-to-python
```

```json
{"id":"rust-to-python","status":"fail","bytes_match":true,"saved_receipt":false,"negotiated":["multi_transfer"]}
```

A missing receipt leaves delivery uncertain. Check the delivery before sending another copy.

## Compare two reports offline

Keep both original reports with the result. Use the same OS and contract. For example,
compare the earlier Windows file transfers with the six-job run.

```sh
uv run --frozen --project interop/python python interop/python/pair_matrix.py --compare docs/audits/2026-12-26-pair-windows.json docs/protocol/compatibility/pairs/2026-12-27-windows.json
```

Comparison version 1 joins by job ID, rechecks each observation and fingerprints both inputs.
The four new jobs show `missing` in the baseline. A lost pass or negotiated feature requires
an explanation for that job. Supply `--explanations reasons.json` with a private object like
`{"rust-to-python":"The receiver closed before the final receipt."}`. Only the presence of
a nonblank reason is recorded. A reason never changes a regression into a pass. Missing,
partial, stale, mismatched or failed reports and any loss exit 1. Unreadable inputs exit 2.

The `outside_focus` inventory shows gaps separately from the six jobs. The focused tests
also run [host recovery cases](../../../interop/python/tests/test_app_contract.py), including
a lost receipt and sender process exit. Those results are outside the matrix. Device,
browser, Rust-to-Rust release, independent minimal peer, external app and changing-network runs need
separate evidence. The full check (`scripts/check.py`) runs the live cases against the program that it
built, which adds about a minute on a Windows PC. No job is scheduled.

## Archived minimal peer, opt in

```sh
uv run --frozen --project interop/python python interop/python/pair_matrix.py --peer target/debug/peerdrop --clean-room
```

The runner installs the [archived client](../../../interop/clean-room/README.md) in its own
virtual environment from its frozen lockfile. Each direction sends one generated 4096-byte
file. The runner checks the inbox digest separately from the sender's saved receipt.
The `network` field describes the loopback invitation. The runner does not observe the
path the connection takes. The archived listener can bind other interfaces, so the runner
approves only the generated offer. The empty `negotiated` list comes from the
[archived client's fixed feature list](../../../interop/clean-room/app/peerdrop_lite/peer.py).

Use `--only clean-room-to-rust` or `--only rust-to-clean-room` with `--clean-room` for a
partial run. The separate `clean-room` report cannot satisfy the six default jobs or serve
as input to their `--compare` check. The default inventory describes only those jobs.

## Windows release comparison, 27 December 2026

Both the [released v0.1.0 program](pairs/2026-12-27-v0.1.0-windows.json) and the
[development build](pairs/2026-12-27-windows.json) passed all six cases against
the same Python peer on Windows 11. The version strings match. The revisions and executable
digests differ. The [release archive](https://github.com/Today20092/peerdrop/releases/tag/v0.1.0)
matched both the published SHA-256 and the asset digest. The comparison found no lost
features. This matrix checks each command against Python.

```sh
uv run --frozen --project interop/python python interop/python/pair_matrix.py --compare docs/protocol/compatibility/pairs/2026-12-27-v0.1.0-windows.json docs/protocol/compatibility/pairs/2026-12-27-windows.json
```

For a direct transfer between Rust builds, set `PEERDROP_PREVIOUS_CLI` to the unpacked
release executable and `PEERDROP_CLI` to the development executable. Both directions
passed on Windows. Each receiver accepted one generated file of two, compared the
saved bytes and verified the skipped file was absent. The sender reported one saved
and one skipped. The two cross-version cases skip without the earlier executable.

```sh
uv run --frozen --project interop/python pytest -q -rs interop/python/tests/test_sidecar.py::test_inspected_selection
```

The separate [independent-client exercise](../../../interop/clean-room/README.md) passed
four checks per run with each of those executables. The unchanged independent implementation
sent and received a folder with both Rust and Python. The runner compared directories and file
digests, including an empty directory, an empty file, a Unicode name and 10,000,000 generated
bytes. The two Python directions ran twice. This does not clear that client's
[failed role checks](dashboard.md).
