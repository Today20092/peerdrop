# Keep the same app through local program changes

Evidence for [#200](https://github.com/Today20092/peerdrop/issues/200) and
[#201](https://github.com/Today20092/peerdrop/issues/201), 27 December 2026 UTC.
The [machine-readable results](trials/local-programs-v1.json) separate recordings from
real process runs. The editor was a single Python file with SHA-256
`e8f7873e025e1593ac853d77d397d35b428703419f65c33565dee74266855acc`.
The driver checked its bytes before and after changing programs. It imports no
PeerDrop or Waft code.

## Support rules for the draft

[peerdrop-app/1](../../bindings/application.md) is the only draft major under
test. There are no released versions of that interface in this matrix. Retain
recordings for the oldest supported, previous and current revision of each major.
Whenever an app major ships, test those three real builds too, including the
newest host against the oldest program. When there are fewer builds, identify
which ones are missing. Do not infer support for another major from the CLI JSON
version, the native wire version or an adapter version.

- Ask for the supported operations before sharing data. A different major,
  unsupported operation or unrecognized required restriction stops before the
  offer. The example requires an explicit `required` list in the opening record.
- A reader can ignore new descriptive fields in a reply, such as a label.
  A request writer sends only supported fields. The [stdio example](../../bindings/stdio.md)
  and [local helper](../../bindings/local-adapters.md) keep strict request shapes.
  New restrictions require support from the reader before any bytes move.
- An unfamiliar outcome, reason, recovery action or required result leaves the
  caller uncertain. A stale delivery ID cannot complete the current job. Retain
  the original record privately. Never launch a command from a response.
- After a lost result, check the same delivery at the same peer. Keep the same
  home when replacing the program. An unreadable or newer record stays intact.
  Stop and restore a compatible reader or ask the recipient before any new
  delivery. A source file or destination filename alone cannot prove a receipt.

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
```

A successful install run prints the native verification and one helper record.
The upgrade command prints eight outcomes and the build identifiers. Keep only
complete successful runs. Mark a failed assertion or process exit as failed,
a missing artifact as skipped and an unavailable binding as unsupported. A partial
run earns no badge. Compare the recorded `contract_blake3` with the checkout before
using these observations for [pair evidence](pairs.md) or the [directory](directory.md).
This historical report does not alter either verdict or any release requirement.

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
