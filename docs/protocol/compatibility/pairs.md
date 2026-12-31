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
separate evidence. [Other peers](#other-peers) has the browser and the minimal peer. The full check
(`scripts/check.py`) runs the live cases against the program that it built, which adds about
a minute on a Windows PC. The [weekly job](../../../.github/workflows/weekly.yml) makes these
reports on Linux and keeps them as `pair-reports`.

## Other peers

Two more peers have their own reports. Compare two runs of the same kind with
`--compare BASE CANDIDATE`. The runner checks the roles, builds, storage, network,
contract and both directions. It rejects a mixed pair of reports. Each report lists
what it leaves out under `outside_focus`. `--only JOB` makes a partial run.

For the browser, two unchanged route refusals give `unsupported` and exit 0. That
confirms the route policy held. It gives no evidence of a successful transfer.
A missing direction, an unexpected delivery or a refusal without an empty inbox
gives `alert` and exits 1. Only the six-job report counts toward the Python matrix.

| Cell | Observed on Windows, 28 December 2026 (UTC) |
| --- | --- |
| `clean-room-to-rust`, `rust-to-clean-room` | `pass`. One generated 4 KiB file, matching digest and one saved receipt |
| `rust-to-browser`, `browser-to-rust` | `unsupported` on a local relay. Both sides refuse the route and no file arrives |

The [clean-room report](pairs/2026-12-28-clean-room-windows.json) and the
[browser report](pairs/2026-12-28-browser-windows.json) are what the two commands below printed.

### Archived minimal peer

```sh
uv run --frozen --project interop/python python interop/python/pair_matrix.py --peer target/debug/peerdrop --clean-room
```

The runner installs the [archived client](../../../interop/clean-room/README.md) in its own
virtual environment from its frozen lockfile, and leaves its code as it is. It checks the
inbox digest apart from the sender's saved receipt. The `network` field describes the
invitation: the runner does not observe the path, and the archived listener can bind other
interfaces, so the runner approves only the generated offer.

For the failing control add `--control`. The receiver then says no in each direction, so
both cells fail with no bytes and no receipt, and the run exits 1.

This pass does not clear the client's three failed role checks in [its reports](dashboard.md):
`scenario.a_decline_no_answer` and `malformed.initiator.progress_with_both_forms` as a
sender, and `malformed.acceptor.progress_with_both_forms` as a receiver.

### Web page over a volunteer relay

This [separate Linux study](../../../interop/studies/volunteer_browser.py) runs the command,
Chromium, an HTTPS page and an HTTPS relay in a network namespace with only loopback.
It requires Bash, GNU coreutils, awk, uv, util-linux, iproute2, OpenSSL 3, NSS `certutil`
and the kit's Playwright Chromium. The host must allow a regular user to create
user namespaces, mount a temporary filesystem there and set up loopback.
Some Ubuntu AppArmor profiles restrict these operations. Use a test environment
that allows them and leave the host policy in place.

Build the command and page as in [VERIFICATION.md](../../agents/VERIFICATION.md).
Keep the checkout, builds, environment and browser outside `/run` and `/tmp`.
Sync the dependencies before the offline run. Use a fresh output filename
and record the revisions used for the command, page and study with the report.

```sh
uv sync --frozen --project interop/python
(set -C && bash interop/studies/volunteer_browser.sh target/debug/peerdrop target/web > ../volunteer-pairs.json)
```

The script creates a temporary certificate authority and trusts it only in its test home.
It puts a name under `.test` on a benchmarking address that the volunteer list accepts.
No public relay or certificate service takes part.

Each direction runs with the page set to durable storage and then to downloads.
The study first requires `private_only` to refuse the route. With volunteer relays enabled
under `auto`, it checks the relay path, the receipts and all 1,048,593 generated bytes.
A browser download counts as `received`, even when the test can read the downloaded file.
The page's receive setting does not change how the command saves a file. The command
refuses an uninvited sender, then requires a one-use grant for that page and an approval.
The script answers that request for its generated file. The relay counts both legs together.

In the [29 December 2026 run](pairs/2026-12-29-volunteer-browser-linux.json), Chromium 161
and the command exchanged four files and refused all four disallowed routes.
The Downloads receiver returned `received`. The other receivers returned `saved`.
The command and page ran on Ubuntu under WSL at `4f9a4e75`. Their source and Cargo
lockfile match [the merged candidate](https://github.com/Today20092/peerdrop/commit/e8623c69f9483badda0ea9615fd3a1f80e115e1a).
That run used the draft contract `04add693`.

The [30 December repeat](pairs/2026-12-30-volunteer-browser-linux.json) used the
[0.3.1 candidate](https://github.com/Today20092/peerdrop/commit/581df93d429dca8a95952a411f7d6951729faedb) on
Ubuntu under WSL with the frozen v2.0 contract `4bd5b798` and
[the same study scripts](https://github.com/Today20092/peerdrop/tree/009488ae7baf877371787379fe87d4750f91c4ab/interop/studies).
All four transfers and all four route refusals had the same outcomes.
Both reports identify the command, page and study files by digest.

This checks the two peers on one machine. It gives no public relay speed or uptime.

The weekly job runs the same script on Linux and keeps its report as `browser-relay.json`.
The script writes the report only after all eight cells had their expected outcome. A cell
that fails, or a run that cannot start, leaves the file empty and makes the job red. The log
then names the last cell that started. `browser.json` beside it is the refused route below.

### Web page

Build the page and its tool as [VERIFICATION.md](../../agents/VERIFICATION.md) says, then run
the command below.

```sh
uv run --frozen --project interop/python python interop/python/pair_matrix.py --peer target/debug/peerdrop --browser target/web --web-tool target/debug/examples/web
```

A page is only reached by a relay, and a test must use one on this device. The command
names a relay only under `private_only`, and a page counts its relay as public, so the
[route rules](../peerdrop-v2.md) (§5.2) leave the two without a route. The runner puts an
`https` front with a throwaway certificate before the test relay, offers a generated file in
each direction and records `unsupported` only if the route is refused and nothing arrives.
It exits 0 then, and 1 on anything else, a delivery included.

No file should pass in this control. The [volunteer study](#web-page-over-a-volunteer-relay)
and [native library tests](#native-rust-library-and-browser) check routes both peers allow.
The role reports check the
page against the [scripted peer](README.md) with real bytes.

### Native Rust library and browser

The [browser suite](../../../interop/python/browser/test_browser.py) tests
the library separately in both storage modes. Both peers use only the same loopback relay. The
native [web tool](../../../crates/peerdrop-web/examples/web.rs) sends a
1,048,579-byte generated file to a page. The test accepts the offer, checks
the receipt and reads the bytes again after a reload, or checks the download
in download mode. If the browser has no private storage, the durable case
is skipped and the download case still runs. The page then sends to a fresh native
receiver that expects its peer ID. It checks the saved receipt and the file
on disk.

On 28 December 2026 both directions passed in Chromium, Firefox and WebKit on
Linux and Windows. On Windows, Chromium and Firefox passed with private
storage and with downloads. WebKit passed with downloads and skipped
the durable case because the page could not open private storage.
Some [Windows WebKit receipts](../../benchmarks/release-verification.md#windows-webkit-receipts-28-december-2026)
took over 40 seconds. This covers a local relay, with no claim about Safari, a public relay
or the command's private relay policy. With the page and web tool built and
`PEERDROP_WEB` and `PEERDROP_WEB_TOOL` set as in the browser suite, run

```sh
uv run --frozen --project interop/python python -m pytest -q interop/python/browser/test_browser.py -k native_library
```

## Published Windows and Linux commands, 28 December 2026

Both x86-64 releases ran on Windows 11 and Ubuntu 26.04.1 with kit 1.1.0
and contract `3da505f2179d`. The Python jobs kept every negotiated feature.
Use the BLAKE3 digest in each report to identify the peer. The Linux reports
use checkout `8ed5309d`. The Windows reports record `6fca02ed` before
a rebase that changed only extension docs.

| Peer | 0.1.0 | 0.2.0 | Comparison |
| --- | --- | --- | --- |
| Windows, Python | [6 passed](pairs/2026-12-28-releases/v0.1.0-python.json) | [6 passed](pairs/2026-12-28-releases/v0.2.0-python.json) | Pass |
| Windows, archived client | [2 passed](pairs/2026-12-28-releases/v0.1.0-clean-room.json) | [2 passed](pairs/2026-12-28-releases/v0.2.0-clean-room.json) | Pass |
| Windows, browser over local relay | [2 refusals](pairs/2026-12-28-releases/v0.1.0-browser.json) | [2 refusals](pairs/2026-12-28-releases/v0.2.0-browser.json) | Unsupported |
| Linux, Python | [6 passed](pairs/2026-12-28-linux/v0.1.0-python.json) | [6 passed](pairs/2026-12-28-linux/v0.2.0-python.json) | Pass |
| Linux, archived client | [2 passed](pairs/2026-12-28-linux/v0.1.0-clean-room.json) | [2 passed](pairs/2026-12-28-linux/v0.2.0-clean-room.json) | Pass |

To reproduce the last column, use the [offline comparison](#compare-two-reports-offline)
at `8ed5309d` with both files from one row. The comparison checks the local
contract too. It returns `alert` with a different draft. Rerun the pairs
on that draft before drawing a conclusion. See also the
[upgrade and rollback results](local-programs.md#switch-between-two-published-commands)
and the [three-release window on 0.3.0, 0.3.1 and 0.3.2](local-programs.md#three-release-window-on-030-031-and-032).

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
