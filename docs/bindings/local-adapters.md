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

A helper owns one leg. The calling app owns consent, destination policy, cancellation and the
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
Each uses only the standard library. Save your program as `helper.py` (1 to 65,536
bytes) beside `manifest.json` (one UTF-8 line, at most 1,024 bytes including LF).
For the upload trial use this manifest.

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
`trials.install` computes the digest itself and approves whatever it gets. Use it
only in the lab.

Copy [adapter.py](../../interop/local/adapter.py) to a separate folder with no
personal files or accounts available. Put the reviewed package in `fixture/`.
Run this beside `adapter.py` to print its ID (use `python` on Windows).

```sh
python3 -c "from pathlib import Path; from adapter import package_id; print(package_id(Path('fixture/manifest.json').read_bytes(), Path('fixture/helper.py').read_bytes()))"
```

Check it against the owner's approval. Save this as `test_helper.py` beside
`adapter.py` and run `python3 test_helper.py DIGEST` with the approved ID.

```python
from hashlib import sha256
from pathlib import Path
import sys
from adapter import Installation, Item, catalog, transfer

pin = sys.argv[1]
trusted = [Installation(Path("fixture"), pin)]
assert pin in catalog(trusted)
requirements = dict(
    operation="upload", target="receiver-a", route="loopback-https", identity="pinned-tls", evidence="http-200"
)
sample = bytes(range(256)) * 65
items = [Item(len(sample), sha256(sample).hexdigest(), sample)]
# This decision is only for the generated sample and the reviewed test helper.
result = transfer(trusted, pin, requirements, items, consent=True, stopped=lambda: False, timeout=5)
assert result == ("acknowledged", ())
```

For a fetch, use `Item(size, expected_sha256)` without source bytes. Get the
expected digest from a source the app trusts before the transfer, never from
the helper.

`catalog(trusted)` maps each approved digest to its manifest fields. It silently
omits missing, invalid or changed packages.
`requirements` must contain exactly the manifest's `operation`, `target`, `route`,
`identity` and `evidence`. A stronger or weaker policy returns `unsupported`
without launching the helper. So does `evidence="saved"`, even if it matches.

Pass a function that returns `True` to stop, such as `stopped=event.is_set`.
By default it always returns `False`. The timeout starts at the call and defaults
to 5 seconds. The result is `(state, fetched)`. For `received`, `fetched` is a
tuple of byte strings in request order. Otherwise it is `()`.

| State | When |
| --- | --- |
| `unavailable` | No approval or the package no longer passes inspection |
| `unsupported` | Policy mismatch, `saved`, wrong item count, declared size outside 0–65,536 bytes, missing upload source or extra fetch source |
| `changed` | Upload bytes differ from the expected size or digest |
| `declined` | Consent is not `True` or the helper declines |
| `cancelled` | Stop or timeout before dispatch, or the helper reports cancellation |
| `acknowledged` | Helper acknowledges the upload |
| `received` | Helper reports receipt and every fetched size and digest matches |
| `unconfirmed` | Stop or timeout after dispatch, launch failure, nonzero exit, missing or invalid reply, wrong fetched size or digest |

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
The host rechecks the package and copies only `helper.py` into that folder.
Put absolute paths to the foreign program and its settings in the reviewed helper.
Use no shell or command search. Direct caches and temporary files to `.`.
Close every unrelated handle.

1. Authorization is always a new local decision. No PeerDrop grant, file path,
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
   The host never retries automatically.

```text
host    {"v":1,"op":"upload","items":[{"slot":0,"fd":3,"size":16640}]}
helper  {"v":1,"state":"acknowledged"}

host    {"v":1,"op":"fetch","items":[{"slot":0,"fd":4,"size":5},{"slot":1,"fd":6,"size":1024}]}
helper  {"v":1,"state":"received"}
```

Report `declined` or `cancelled` only when certain. For uploads the host must
trust that report. It cannot verify that no bytes left. For fetches it rejects
either reply if any item bytes arrived. The host drains all pipes together,
bounds each result and returns only checked bytes. A size or digest mismatch
on either fetched item returns `("unconfirmed", ())` and exposes neither.
The calling app maps slots to destinations and applies [storage policy](storage.md).
Neither an HTTP acknowledgement nor a checked collection is a native `saved` receipt.

## Trust and removal

**Review and approval of the source are the sample host's only protection
against hostile code.** Helpers run with your access to files and the network.
The host sets no limits on memory, CPU or process count.

Cleanup targets a [job](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)
on Windows and the process group elsewhere. Keep child programs in that group.
In the [Linux trial](../protocol/compatibility/local-programs.md#rclone-upload),
a helper's child in a new session survived cleanup and read the item after
`transfer` returned `declined`. Holding the reply pipe open also kept a host
reader thread and descriptor alive after timeout until the child exited.

The release trials add a disposable, loopback-only Linux namespace. They trust the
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
[Magic Wormhole for Python](../protocol/compatibility/wormhole.md#on-windows).
The sample does not run a desktop helper in a browser or mobile app. In those deployments a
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
