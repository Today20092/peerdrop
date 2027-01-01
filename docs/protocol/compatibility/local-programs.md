# Keep the same app through local program changes

Evidence for [#200](https://github.com/Today20092/peerdrop/issues/200) and
[#201](https://github.com/Today20092/peerdrop/issues/201), 27 December 2026 UTC.
The [machine-readable results](trials/local-programs-v1.json) separate recordings from
real process runs. The editor was a single Python file with SHA-256
`e8f7873e025e1593ac853d77d397d35b428703419f65c33565dee74266855acc`.
The driver checked its bytes before and after changing programs. It imports no
PeerDrop or Waft code.

## Support rules for the draft

[peerdrop-app/1](../../bindings/application.md) is the only app interface major
under test, and it remains **draft**. The rules below are proposed for every
app interface major; declaring `peerdrop-app/1` stable is the owner's decision.
Do not treat a draft window or a CLI release series as a stable app interface
major.

| App interface major | Status | Local program support window (oldest supported / previous / current) | Newer app on older program (same major) | Incompatible major |
| --- | --- | --- | --- | --- |
| `peerdrop-app/1` (recorded) | `draft` | `draft-1` / `draft-2` / `draft-3` | Native `send` and `check` keep working; newer `external` or extra required fields stop with `unsupported` before any offer | `peerdrop-app/2` or unknown `required` stops with `unsupported` before any offer |
| `peerdrop-app/1` (published CLI, JSON `v: 1`, wire `/peerdrop/2` 2.0) | `draft` | `0.3.0` / `0.3.1` / `0.3.2` (`0.2.0` speaks draft v2; `0.1.0` is outside the window) | Discover operations via `describe`; native `send` and `check` keep working; commands absent from the older `describe` stop before any offer | Mismatched `app` major, `hello` `v != 1` or CLI JSON `v != 1` stops before any offer or home creation |

Rules for every app interface major (`peerdrop-app/N`):

- **Three-program support window:** every app major tests an unchanged app
  against the **oldest supported**, **previous** and **current** local program
  releases in that major, including upgrades and rollbacks across all ordered
  pairs and lost-reply recovery with the same home and delivery ID. Retain
  recordings for all three revisions of each major. When fewer real builds
  exist, identify which ones are missing. Local programs older than the oldest
  supported release (such as `0.1.0`, which ignores `needs` and drops unknown
  record fields) are `unsupported`, not silently downgraded. Do not infer
  support for another app major from CLI JSON `v`, wire `/peerdrop/2` or an
  adapter version.
- **Newer app against an older program (same major):** discover supported
  operations before sharing data (`hello` / `ready.operations` on stdio or
  `describe` on the CLI). Operations advertised by the older program keep
  working when the request uses only fields and options that program supports.
  Newer operations absent from the older program's list (such as `external`, or
  bridge commands added in `0.3.2` when running `0.3.0` or `0.3.1`) and
  requests with new required restrictions are refused locally with
  `unsupported` before any offer, prompt or transfer.
- **Refusing an incompatible major before any data moves:** on the stdio
  sidecar, the host sends `{"op":"hello","v":N}`; an unsupported `v` gets
  `{"event":"error","reason":"unsupported_version"}` and exit 2, and a
  mismatched `ready.app` major (such as `peerdrop-app/2`) or `ready.v` makes
  the host stop before sending any job request. On a CLI wrapper, a different
  `app` major, different CLI JSON `v`, unsupported CLI release or unrecognized
  `required` entry stops with `unsupported` before creating a home, opening a
  socket or prompting a receiver.
- **Fields and restrictions:** a reader may ignore new descriptive fields in a
  reply, such as a label. A request writer sends only supported fields. The
  [stdio example](../../bindings/stdio.md) and
  [local helper](../../bindings/local-adapters.md) keep strict request shapes.
  The example requires an explicit `required` list in the opening record. New
  restrictions require support from the reader before any bytes move.
- **Unknown results and recovery:** an unfamiliar outcome, reason, recovery
  action or required result leaves the caller uncertain. A stale delivery ID
  cannot complete the current job. Retain the original record privately. Never
  launch a command from a response.
- **Lost replies and unreadable records:** after a lost result, check the same
  delivery at the same peer. Keep the same home when replacing the program. An
  unreadable or newer record (including an unknown entry in `needs`) stays
  intact. Stop and restore a compatible reader or ask the recipient before any
  new delivery. A source file or destination filename alone cannot prove a
  receipt.

## Three-release window on 0.3.0, 0.3.1 and 0.3.2

On 1 January 2027 UTC, the unchanged editor (`interop/local/app.py`, SHA-256
`654ea948afb7c179ed0590a4615326955f4a6de9d8d50358cddaad09e0b6abd5`) ran in a
loopback-only Linux namespace against the published x86-64 archives for
[0.3.0](https://github.com/Today20092/peerdrop/releases/tag/v0.3.0) (oldest
supported), [0.3.1](https://github.com/Today20092/peerdrop/releases/tag/v0.3.1)
(previous) and [0.3.2](https://github.com/Today20092/peerdrop/releases/tag/v0.3.2)
(current). Every download matched both its published `.sha256` file and its
GitHub release asset digest. The machine-readable record
[local-programs-2027-01-01.json](trials/local-programs-2027-01-01.json) feeds
the [interoperability dashboard](dashboard.md) and directory builder
(`interop/python/registry.py`) under `local_programs`.

| Role in window | Release | Archive SHA-256 (prefix) | Binary SHA-256 (prefix) | `describe` commands |
| --- | --- | --- | --- | ---: |
| Oldest supported | `0.3.0` | `a9c70de3830a` | `df1e00b1f16a` | 29 |
| Previous | `0.3.1` | `46ed56372b9f` | `fb944c893abb` | 29 |
| Current | `0.3.2` | `5f48833216c8` | `7797afdff1e9` | 38 |

Summary on contract `1642fcb394c6`, wire `/peerdrop/2`, draft `peerdrop-app/1`
(unsupported, skipped and failed stay separate):

- **15 passed:** `accept`, `decline` and `cancel` on each of `0.3.0`, `0.3.1`
  and `0.3.2` (9 runs), plus all 6 cross-version lost-reply upgrade and
  rollback checks (`0.3.0` → `0.3.1`, `0.3.0` → `0.3.2`, `0.3.1` → `0.3.0`,
  `0.3.1` → `0.3.2`, `0.3.2` → `0.3.0`, `0.3.2` → `0.3.1`). Every run prompted
  once, kept the unchanged app digest and saved one verified file on `accept`
  and `lose`.
- **5 unsupported (refused as required):** a newer app asking `0.3.0` or
  `0.3.1` for an operation absent from `describe` (`external`, or a new
  required field) stopped with `unsupported` before any offer (`0` prompts);
  `peerdrop-app/2`, an unknown `required` entry and CLI JSON `v: 2` stopped
  before any offer (`0` prompts); POSIX descriptor passing on Windows and
  browsers remains `unsupported`.
- **12 passed with installed helpers:** LocalSend 1.19.1 and sendme 0.37.3, each
  across all six directions between the three releases. The approved helper still
  worked after the command changed, and its replaced package needed new consent.
  After its removal, a native send prompted once and saved the file.
  `acknowledged` from LocalSend is its HTTP answer, never a saved receipt
  ([runs](trials/helpers-upgrade-2027-01-01.json)).
- **1 skipped:** a stable `peerdrop-app/1` major (awaits the owner's stability
  decision).
- **0 failed.**

The [first run](trials/local-programs-2026-12-31.json), on contract `737f4b97255a`, had the same
19 driver results. It skipped the helpers.

The unchanged [stdio host tests](../../../interop/python/tests/test_sidecar.py)
also passed all 6 cross-version lost-receipt swaps across `0.3.0`, `0.3.1` and
`0.3.2` (`test_unchanged_host_across_three_release_window`), plus offline checks
that the host refuses `peerdrop-app/2`, `v: 2`, `unsupported_version` and
operations absent from an older child's `ready.operations` before sending a job.

## What ran

The [recorded engine](../../../interop/local/engine.py) replays
[requests and revisions](../../bindings/upgrade-cases.json) against the existing
[event examples](../../bindings/send-traces.json). The unchanged editor supports
the third revision's external operation. The first and second offer native send
and check only. Each has its own configuration digest and uses the same simulator.
Every case has a fresh directory.

| Evidence | Cases | Result |
| --- | --- | --- |
| Recorded native send | Accept, decline and cancel on each of three draft revisions | 9 passed |
| Recorded lost reply | All nine ordered version pairs including both rollback directions and same-version restarts | 9 recovered one file with one prompt each |
| Native CLI to the Python peer | Accept, decline and cancel with the [0.1.0 release](https://github.com/Today20092/peerdrop/releases/tag/v0.1.0) and a local debug build | 6 passed |
| Native CLI after commit | Drop the Python peer's final reply. Reopen the same sender home with the other CLI in each direction. | 2 recovered one 4,096-byte file with one prompt each |
| Installed upload | LocalSend 1.19.1, original and updated package | 16,640 checked bytes per run. HTTP acknowledgement only |
| Installed collection fetch | sendme 0.37.3, original and updated package | Both slots verified each time, 5 and 1,024 bytes. No native receipt |
| After each removal | An explicit native send with PeerDrop 0.1.0 | Two new jobs each saved 16,640 bytes |

The [live driver](../../../interop/studies/upgrade.py) reads `describe`, uses
CLI JSON v1 and sends once over `/peerdrop/2`. It drops a final reply only after
the Python receiver has committed the expected bytes. The new process runs
`describe` and `check`. It never issues `retry`. The other CLI has a measured SHA-256
and unknown source revision. These are two concrete builds of the public command.
There is no ordering claim for them, or evidence of three released app builds.

The [installation study](../../../interop/studies/installed.py) checks the SHA-256
of all three [unmodified releases](bridges/targets.json). It verifies an upload
in the receiver's directory and an ordered collection in the caller's memory.
The two package revisions use the same executable with different manifests. Both
require separate approvals and destination selections. A changed executable also
invalidates approval. Fresh native transfers use the same editor after removal.

## Node.js and Bun after a rollback

On 28 December 2026 the same [example](../../../interop/node/swap.mjs) ran with
the 0.1.0, 0.2.0 and 0.1.0 commands in that order. Both releases use JSON
version 1. On Linux, the original client let the older command send a file
using an invitation meant for a fetch. The receiver accepted it and saved
the matching bytes. The example caught the mistake on both 0.1.0 runs.

The [updated client](../../bindings/packages.md#use-the-command-from-nodejs-or-bun)
checked the program version before each operation. The same private package
ran on Windows and Linux with Node.js and Bun. On both 0.1.0 runs it returned
`unsupported` for send, fetch and check before creating a home. On 0.2.0 both wrong operations
were refused locally, the receiver could accept and decline, and send and
fetch each delivered 65,537 matching bytes over loopback. The
[record](trials/sdk-rollback-2026-12-28.json) gives the hashes and versions.

To repeat the rollback control, set `PEERDROP_PREVIOUS_CLI` to the absolute
path to 0.1.0, install the [package tools](../../bindings/packages.md) and run
`uv run --frozen --project interop/python pytest interop/python/tests/test_sdk_package.py -k node_consumer`.
Run the live package example with 0.2.0 separately.

For an existing delivery on Linux, keep one app process, home and delivery ID.
Send once using 0.2.0, let the receiver finish, then ignore the reply in the
app. Point the same executable path at 0.1.0 and call `check`. Only `describe`
ran and the client returned `unsupported`. The earlier result was still
unknown to the app. Restore 0.2.0 at that path and check
again. Both runtimes got `arrived`, with one send, one approval and one
matching file. This simulates an app losing the answer after delivery.
The earlier native study tests loss on the wire. These two releases do
not establish a three-release support window.

## Run again on the current contract

The [second record](trials/local-programs-v1-b339cd6.json) repeats every run above on
27 December 2026 with commit `b339cd6` and contract `deb30b80f739`. Each case had the same
outcome as before. The other CLI is the Linux package that CI built for commit `9377ccc`,
so its source is known this time. The editor differs from the first record only because
`--help` was added to it. The first record stays as it was, because other evidence refers to it.

The runs used Ubuntu 26.04 under WSL 2. Its kernel adds an unused `tunl0` device to each
new network namespace, and the harness then stops with `RuntimeError`, as it accepts only
loopback. Set `sysctl net.core.fb_tunnels_only_for_init_net=1` as root for the run, then
set it back to `0`.

## Switch between two published commands

On 28 December 2026 the same editor ran against the Linux x86-64 archives for
[0.1.0](https://github.com/Today20092/peerdrop/releases/tag/v0.1.0) and
[0.2.0](https://github.com/Today20092/peerdrop/releases/tag/v0.2.0) on Ubuntu 26.04.1.
The [eight observations and build digests](trials/cli-upgrade-2026-12-28.json)
come from the [loopback driver at 47bab0d](https://github.com/Today20092/peerdrop/blob/47bab0d433c480369859ab32a8761844559bcb25/interop/studies/upgrade.py).
The app file retained its original digest in every run.

| First command → replacement | Accept | Decline | Cancel | Final reply lost |
| --- | --- | --- | --- | --- |
| 0.1.0 → 0.2.0 (`release-to-local`) | Saved | Empty inbox | Empty inbox | One verified file |
| 0.2.0 → 0.1.0 (`local-to-release`) | Saved | Empty inbox | Empty inbox | One verified file |

Each offer prompted once. In the last column the receiver saved the bytes before
the reply was dropped. The replacement ran `check` with the same home and delivery
ID. Neither run sent a second copy. These are two versions of the command using
the draft editor interface. There are still no three released app builds to compare.

To repeat just this part, verify both release archives first. In the upgrade command
below, use the 0.1.0 executable for `CLI`, the 0.2.0 executable for `OTHER` and
its unpacked SHA-256 from the observations for `OTHER_SHA256`.

### Host tests with each command

The [stdio host tests](../../../interop/python/tests/test_sidecar.py)
ran at `8ed5309d` with each Linux release. Each passed 47 tests and skipped
the two that need another build. With both releases supplied, all five
`test_inspected_selection` cases passed, including 0.1.0 sending to 0.2.0
and 0.2.0 sending to 0.1.0. The chosen file arrived and the other stayed out.

To repeat the mixed run, set `PEERDROP_CLI` to the 0.2.0 executable and
`PEERDROP_PREVIOUS_CLI` to 0.1.0, then run

```sh
uv run --frozen --project interop/python python -m pytest -q interop/python/tests/test_sidecar.py -k test_inspected_selection
```

## Reproduce

For an exact match to the recorded editor, driver and helper digests, use the
[source from the trials](https://github.com/Today20092/peerdrop/tree/a1a66daf0aa794b74c0d1018bee44be757287a79/interop).
Adding `--help` changed those files. Check the outcomes separately when running
a newer revision and review each new helper digest before approving it.

Use Python 3.12 or later and the frozen Python project. The replay needs no
network. On Windows the POSIX handle examples report `unsupported`.

```sh
uv run --frozen --project interop/python python -I interop/local/trials.py
uv run --frozen --project interop/python pytest -q -W error interop/python/tests/test_local_trials.py
```

For the real runs use the [Linux prerequisites and pins](bridges.md).
Set `CLI` to the verified PeerDrop 0.1.0 executable, `LOCALSEND` and `SENDME` to the
two verified releases, `OTHER` to a different trusted local PeerDrop build and
`OTHER_SHA256` to its independently recorded digest. The harness verifies both CLI
digests in a disposable environment with only loopback available.

```sh
sh interop/studies/isolated.sh installed localsend "$LOCALSEND" "$CLI"
sh interop/studies/isolated.sh installed sendme "$SENDME" "$CLI"
sh interop/studies/isolated.sh upgrade "$CLI" "$OTHER" "$OTHER_SHA256"
sh interop/studies/isolated.sh upgrade "$OLDEST" "$OLDEST_SHA256" "$PREVIOUS" "$PREVIOUS_SHA256" "$CURRENT" "$CURRENT_SHA256"
```

To repeat the three-release stdio host window test, set `PEERDROP_OLDEST_CLI`
(`0.3.0`), `PEERDROP_PREVIOUS_CLI` (`0.3.1`) and `PEERDROP_CLI` (`0.3.2`) to
the verified Linux executables and run:

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_sidecar.py -k three_release_window
```

To replace the command during an `installed` trial, append `"$OTHER" "$OTHER_SHA256" forward`.
Use `reverse` to start with the second command. The trial expects the second
executable to report 0.2.0. For a 0.3.0, 0.3.1 or 0.3.2 command, add its version after the direction.

A successful install run prints the native verification and one helper record.
The upgrade command with two builds prints eight outcomes and the build identifiers.
With three builds it prints 19 outcomes, then a report on its last line. Save that line
as `window.json` and read it with
`uv run --frozen --project interop/python python interop/python/registry.py --local-program window.json --table`.
The published record adds the archive details, the helper runs, one unsupported binding
and one skipped case. `installed` accepts only the pinned command in
[targets.json](bridges/targets.json) as `CLI`. To use two later releases, change `release` and
`binary_sha256` under `native` in a temporary copy of the repository and run that copy. Keep only
complete successful runs. Mark a failed assertion or process exit as failed,
a missing artifact as skipped and an unavailable binding as unsupported. A partial
run earns no badge. Compare the recorded `contract_blake3` with the checkout before
using these observations for [pair evidence](pairs.md) or the [directory](directory.md).
This historical report does not alter either verdict or any release requirement.

## rclone upload

On 31 December 2026, a newcomer (Gemini 4 Neon) was asked to build and test
a helper using only the [guide](../../bindings/local-adapters.md) and its links
at `858dcb33`. On Ubuntu with Python 3.14.4, the unchanged host acknowledged
an rclone 1.76.1 WebDAV upload over loopback HTTPS. All 16,640 generated bytes
matched on disk. The trial covered neither fetch nor Windows.

The agent guessed how to supply program and settings paths in an empty
environment. It read the host source to find the exact policy match, stop
callback, five-second timeout and return values.

Stopping before launch gave `cancelled`. A mid-upload stop and a silent receiver
gave `unconfirmed`. Stronger and weaker policies gave `unsupported`. Changing
one byte or removing the package gave `unavailable` on the next call. An upload
already running finished after removal. Separate hostile helpers exposed the
[limits of process cleanup](../../bindings/local-adapters.md#trust-and-removal).

## croc fetch

At `afdf8f5c`, a [second newcomer](https://github.com/Today20092/peerdrop/issues/200#issuecomment-8245803164)
used the guide alone to fetch 4,096 bytes and an empty file with croc 11.7.5 over
Ubuntu loopback. Both files matched, and all six failure cases behaved as predicted.

## Limits found during review

An initial run lost the upload handle when the launcher had closed stdin.
The host now moves all item handles above 2 before redirecting the standard
streams. An expired request can no longer start an adapter. The editor stops on
unfamiliar reasons, and the model preserves a missing or malformed intent even
if there is already a receipt. The regression suite includes a deliberately wrong
editor that returns success on an unfamiliar outcome. It also checks duplicate
terminal records, invalid item data, cancellation after launch and a silent exit.
The host continues checking cancellation after the last reply pipe closes.
A stop during the wait for the process to exit leaves the result unconfirmed.

No tests here install a system service, grant access to real files, contact a public
directory or exercise a mobile app. Production authorization, package distribution
and independent review remain open.
