# Install an optional transfer helper

Draft `peerdrop-adapter/1` for [#200](https://github.com/Today20092/peerdrop/issues/200).
An editor can show a new destination after a local administrator approves a package.
The [sample editor](../../interop/local/app.py) and [host](../../interop/local/adapter.py)
need no list of protocol names. This is a local experiment with generated data. PeerDrop
0.1.0 neither scans for nor launches helpers.

| When you need to | Use |
| --- | --- |
| Drive a native transfer | The [application contract](application.md) |
| Move bytes to or from a different protocol | An explicitly selected helper, as below |
| Carry a native session over a different transport | The [transport driver](../protocol/conformance/driver.md) |
| Test a peer against the specification | The [kit adapter](../protocol/conformance.md#write-an-adapter) |

A helper owns one leg. The host owns consent, destination policy, cancellation and the
final decision. [Waft's transfer code](https://github.com/Today20092/waft/blob/f69f451e580f7313f905f8f6538ff6c58d4cd8b9/crates/waft-core/src/transfer/carrier.rs#L1-L18)
separates progress from the final result. [Git's remote helpers](https://git-scm.com/docs/gitremote-helpers#_description)
declare the operations they implement. We read a local manifest before starting a
process so even opening the picker runs no helper code.

## Try it with no network

From a checkout using Python 3.12 or later, run the following. On Windows write
`python` for `python3`.

```sh
python3 -I interop/local/trials.py
uv run --frozen --project interop/python pytest -q -W error interop/python/tests/test_local_trials.py
```

Look for `scope: simulation`, two helpers and the same editor digest throughout. The
[runner](../../interop/local/trials.py) copies the editor and helper packages outside
the checkout. It adds one, selects it, runs it, changes its package version, verifies
the old approval no longer works, selects it afresh, then removes it. An ordinary
native request still works. The [release trials](../protocol/compatibility/local-programs.md)
replace the simulated legs with unmodified commands on Linux.

## Make a package outside the checkout

Start with [upload.py](../../interop/local/upload.py) or [fetch.py](../../interop/local/fetch.py).
Each runs with the standard library alone. Save your program as `helper.py` beside a
`manifest.json` containing **one** UTF-8 line ending in LF. This example describes the
upload trial.

```json
{"v":1,"protocol":"localsend-v2.2","release":"1.19.1","version":"trial-1","operation":"upload","route":"loopback-https","identity":"pinned-tls","evidence":"http-200","target":"receiver-a"}
```

The version number `v` selects the interface. `version` identifies your adapter.
`release` names the tested foreign program. Each other field is a lowercase ASCII
identifier of 1 to 63 characters that starts with a letter or digit and can also
contain `.`, `_` and `-`. The target is a locally configured handle. This trial has
one target, route and operation per package. `upload` sends one item and `fetch`
receives one or two. A future multi-target design needs its own selection review.

The package ID is lowercase SHA-256 over the exact manifest bytes, one zero byte,
then the exact Python file bytes. The owner supplies this ID independently along
with a local directory. A digest identifies bytes. It does not prove authorship.
Review the source, its dependencies and requested access before approving a digest.
The lab's `install` function approves only its own fixed test inputs.

For a local contract test, copy [adapter.py](../../interop/local/adapter.py) into a
separate folder beside this script. Keep the reviewed package in `fixture/` beside
them. Pass the approved digest as the only argument. Use `python3 test_helper.py DIGEST`
in that separate folder with no personal files or accounts available.

```python
from hashlib import sha256
from pathlib import Path
import sys
from adapter import Installation, Item, catalog, transfer

pin = sys.argv[1]
trusted = [Installation(Path("fixture"), pin)]
assert pin in catalog(trusted)
policy = dict(
    operation="upload", target="receiver-a", route="loopback-https", identity="pinned-tls", evidence="http-200"
)
sample = bytes(range(256)) * 65
items = [Item(len(sample), sha256(sample).hexdigest(), sample)]
# This decision is only for the generated sample and the reviewed test helper.
assert transfer(trusted, pin, policy, items, consent=True) == ("acknowledged", ())
```

An app can assign any new protocol name in the approved manifest. It can show
that name, the endpoint handle, the route and what the recipient can confirm. It
must obtain a fresh choice for this exact package and operation. Unavailable,
unsupported, decline and cancellation all stop here. A native refusal never opens
the helper picker automatically. A link, discovery message or remote peer cannot
supply a program, a package location, an approval or a launch command.

## Speak to the host

An approved Python helper runs once. This example uses isolated Python, a temporary
working directory, an empty environment (Windows needs `SYSTEMROOT` for any socket) and
[descriptor passing](https://docs.python.org/3/library/subprocess.html#subprocess.Popen),
or on Windows a [list of the handles to inherit](https://docs.python.org/3/library/subprocess.html#subprocess.STARTUPINFO.lpAttributeList).
Check the package again at launch and execute the checked snapshot. Use no shell or
command search. Close every unrelated handle.

1. The host matches operation, destination, permitted network path, identity check
   and evidence against the chosen package. A stricter requirement stops the job.
   Authorization is always a new local decision. No PeerDrop grant, file path,
   prompt or invitation crosses this boundary.
2. Read one JSON line from stdin. Each control frame including LF is at most 1,024
   bytes. Use a unique field name once. Reject an unfamiliar version. The current
   profile has no optional request or response fields.
3. Read or write the assigned descriptors only. The host supplies a read-only
   snapshot for upload, a separate write-only pipe for each fetched item. Never use
   descriptors 0, 1 or 2 for an item. A slot is a local integer in request order.
   Each item has a known length of 0 to 65,536 bytes. Close every stream on exit.
   On Windows an item has `handle` in place of `fd`, a number that
   `msvcrt.open_osfhandle` turns into a descriptor. `item_fd` in the two samples does both.
4. Write one terminal line to stdout, close it and exit 0. Stderr is discarded.
   A timeout, nonzero exit, bad frame, contradictory result or missing reply
   leaves the job `unconfirmed`. The host never retries it automatically.

```text
host    {"v":1,"op":"upload","items":[{"slot":0,"fd":3,"size":16640}]}
helper  {"v":1,"state":"acknowledged"}

host    {"v":1,"op":"fetch","items":[{"slot":0,"fd":4,"size":5},{"slot":1,"fd":6,"size":1024}]}
helper  {"v":1,"state":"received"}
```

The other terminal states are `declined` and `cancelled`. They require a definite
answer and no partial fetched output. Before dispatch the host can cancel with
certainty. After dispatch a stopped helper cannot tell us whether the recipient
committed. Stop local work and retain uncertainty. The host drains all pipes together,
bounds each result and checks the expected lengths and digests before exposing
**either** fetched item. Only the host can map slots to destinations and apply
[storage policy](storage.md). Neither an HTTP acknowledgement nor a checked
collection is a native `saved` receipt.

## Trust and removal

The examples depend on a trusted local directory and the same user's privileges.
A child process can access other files and the network. Isolated Python limits
imports, and passing handles narrows the interface. Neither confines hostile code.
The real studies add a disposable, loopback-only Linux namespace. They trust the
pinned trial dependencies mounted there as well as the helper. Production use needs
a reviewed installer, authenticated publisher, permission boundaries, revocation,
durable receipts and cleanup after process failures.

Remove the approval first. New selections stop immediately. Drain or cancel an
already running job and reconcile its result separately. Remove the package or
restore an earlier reviewed digest and obtain fresh consent. No native state or
protocol upgrade is involved. Directory listing and certification under
[#183](https://github.com/Today20092/peerdrop/issues/183) remain optional.

Linux has the [live results](../protocol/compatibility/local-programs.md). On Windows the
simulated trials pass, and one foreign program ran through the host:
[Magic Wormhole for Python](../protocol/compatibility/wormhole.md#on-windows). When a helper ends or is stopped, the host also ends the
programs that it started. It finds them by a
[job](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects) on Windows,
and by the process group elsewhere. So a helper there MUST NOT start one in a group or
session of its own. The sample
does not run a desktop helper in a browser or mobile app. In those deployments a
bundled adapter still needs an app update or a separately reviewed host integration.
[Waft adoption](https://github.com/Today20092/waft/issues/843) waits for that review
and a released public interface under [ADR 0001](../adr/0001-public-transfer-api.md).

## Keep the editor through a command upgrade

On 28 December 2026, one unchanged editor used each helper on Linux x86-64.
The [six runs and their digests](../protocol/compatibility/trials/helpers-upgrade-2026-12-28.json)
cover the two releases in both orders and a control that kept 0.1.0.
Each run had a fresh home and only loopback networking.

| Helper | Before and after changing the command | Native transfer after removal |
| --- | --- | --- |
| LocalSend 1.19.1 | Both uploads acknowledged. The receiver's 16,640 bytes matched on disk. | One prompt, 16,640 bytes saved |
| sendme 0.37.3 | Both fetches returned the expected 5 and 1,024 bytes. | One prompt, 16,640 bytes saved |

The [driver](../../interop/studies/installed.py) asks each real command for its
operations with `describe`. The local wrapper adds the helper picker. Neither
release installs helpers itself. After the swap, the editor can still find
the approved helper. Replacing its package invalidates the old approval.
The new one needs fresh consent and cannot promise a remote save. Removing
the helper leaves the native command available.

To repeat this study, follow the [isolated Linux setup](../protocol/compatibility/bridges.md)
at revision `68e183f1`, which `git fetch origin pull/311/head` brings. Use the two pinned helper binaries and the verified
Linux x86-64 executables for [0.1.0](https://github.com/Today20092/peerdrop/releases/tag/v0.1.0)
and [0.2.0](https://github.com/Today20092/peerdrop/releases/tag/v0.2.0).
Set `CLI_010`, `CLI_020`, `LOCALSEND` and `SENDME` to their paths.

```sh
pin=f4589a4584df1f1117e980c9980ba4e9b7355db81d43e6cc5935107d9d0edf80
uv sync --frozen --project interop/python
run_peerdrop_installed_study() {
    uv run --frozen --project interop/python sh interop/studies/isolated.sh installed "$@"
}
run_peerdrop_installed_study localsend "$LOCALSEND" "$CLI_010"
run_peerdrop_installed_study sendme "$SENDME" "$CLI_010"
for direction in forward reverse; do
    run_peerdrop_installed_study localsend "$LOCALSEND" "$CLI_010" "$CLI_020" "$pin" "$direction"
    run_peerdrop_installed_study sendme "$SENDME" "$CLI_010" "$CLI_020" "$pin" "$direction"
done
```

The first JSON line measures the native send. The second records the package
digests, programs and outcomes. The contract digest identifies the test kit.
These results cover two CLI releases with the draft editor. The full window
of three published app builds, desktop discovery and phone support remain untested.
