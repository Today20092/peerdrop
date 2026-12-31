# Magic Wormhole as an optional adapter

[Issue #203](https://github.com/Today20092/peerdrop/issues/203) tracks this study.
An unchanged editor transferred generated files in both directions through a local helper.
**Keep Waft's existing adapter.** The [18 observations](bridges/wormhole-v1.json)
and the later ones below cover isolated trials. The released command now has an independent
app example and rollback rehearsal [below](#from-an-independent-app). A released public helper
and an outside app's sign-off still gate [Waft #843](https://github.com/Today20092/waft/issues/843).

## Application contract

Follow [ADR 0001](../../adr/0001-public-transfer-api.md) and the
[local adapter draft](../../bindings/local-adapters.md). The application must name
`magic-wormhole-classic`, the approved package digest, operation, release, route,
expected party and evidence. The user chooses this protocol separately. A holder
of the code has no native PeerDrop identity, pairing, standing grant or receipt.
Require a new decision for any other package, protocol or route. In particular, a
decline, timeout or unsupported direct route must never initiate a second offer.

The [test helper](../../../interop/studies/wormhole_helper.py) takes one upload
stream or returns up to two checked fetch slots. It owns both disposable endpoints.
The editor and host hashes match the [earlier installation trials](local-programs.md).
The helper uses a private pipe or terminal to move the generated code between
the two clients. The host gets only the selected operation's result and any
verified fetch bytes. Neither the code nor the client output belongs in arguments,
reports, diagnostics or persistent state. There is no native transfer in this test.

## What crossed the boundary

[Runner](../../../interop/studies/wormhole.py) on 2026-12-27 UTC, Ubuntu x86-64,
CPython 3.13.18. The Python tool uses `--no-listen`. The Rust peer forces the
loopback transit relay. A new network namespace contains only loopback. The mailbox
and transit processes are local. No public services, accounts or Waft checkout are
available. Each row below covers both directions unless a direction is specified.

| Trial | What the runner checked |
| --- | --- |
| Single file | 4,096 bytes matched in the destination. Upload reported `acknowledged`. Fetch returned `received` and matching bytes. |
| Folder | Both contents matched, 5 and 1,024 bytes. Python to Rust produced a ZIP, Rust to Python a tar. The reader checked the exact names and bytes without extracting paths. The upload uses a fixed split of one stream. The fetch returns two slots. [Below](#rebuilding-a-folder) a whole folder is rebuilt. |
| Required direct route, withheld consent, removed package | The host stopped before starting a client. Outcomes were `unsupported`, `declined` and `unavailable` respectively. |
| Cancel before connection | The test stopped a waiting sender and confirmed its exit before handing off a code. [Below](#stopped-in-the-middle) is what happens later. |
| Refuse the offered file | The receiver declined at its prompt and wrote nothing. The sender failed. The [Rust receiver can return success for a rejection](https://github.com/magic-wormhole/magic-wormhole.rs/blob/0.8.1/cli/src/main.rs#L1070-L1134), so checking its exit code alone would be wrong. |
| Lost helper response | Both foreign clients completed and the file matched. The helper withheld its local reply. The host returned `unconfirmed` and no bytes. |
| Corrupt fetch handoff | After successful transfer the helper changed one byte before returning the slot. The host rejected the digest mismatch and published nothing. This tests the local handoff only. |
| Missing foreign acknowledgement on fetch | In this case only, an instrumented Python receiver exited after [renaming the file and before sending its final reply](https://github.com/magic-wormhole/magic-wormhole/blob/0.25.0/src/wormhole/cli/cmd_receive.py#L307-L313). The unchanged Rust sender failed, the received file matched and the host returned `unconfirmed`. |

`acknowledged` describes a successful foreign exchange. `received` means the host
has checked the requested bytes. Neither proves durable publication or PeerDrop
`saved`. After an uncertain result, stop and ask the recipient to check before
any new transfer. Removing approval prevents new starts. It cannot recall a file.

## Stopped in the middle

[A second runner](../../../interop/studies/wormhole_stop.py) first drove the two programs
alone, without the host, on 2026-12-27 (Ubuntu under WSL 2, CPython 3.13.18). It sent
400 MB and pressed Ctrl-C on one program after the first megabyte arrived. The
[four observations](bridges/wormhole-stop-v1.json) were the same in three runs.

| Receiver | Who stopped | Exit code of the stopped program | Exit code of the other one | Left at the receiver |
| --- | --- | --- | --- | --- |
| Rust 0.8.1 | Sender (Python) | 0 | 1 | **A part of the file under its final name** |
| Rust 0.8.1 | Receiver | 0 | 1 | **A part of the file under its final name** |
| Python 0.25.0 | Sender (Rust) | 0 | 1 | A part under another name |
| Python 0.25.0 | Receiver | 0 | 1 | A part under another name |

So an adapter must not take exit code 0 or a file with the right name as success. It
has to receive into a private folder, and publish only after it checked the size and
the digest. The trials above do that. It also has to remove what is left.

The same runner then stopped the transfer through the
[host](../../../interop/local/adapter.py), in both directions. The host stopped the job
after the first megabyte, or the helper died at that point. The file of 400 MB stands in
for a longer transfer: the item that the host knew about was a small one.

| What happened | What the host said | Two seconds later |
| --- | --- | --- |
| The host stopped the job | `unconfirmed`, no bytes | Neither program ran, and the file no longer grew |
| The helper died | `unconfirmed`, no bytes | The same. **An earlier host left both programs running, and the file grew** |

A part of the file stays at the receiver in all of these. The host cannot remove it, as it
does not know the folder that a helper chose.

## When it has to be direct

[A third runner](../../../interop/studies/wormhole_direct.py) sent 1 MB between the two
programs on 2026-12-27, without the host, and counted what reached the relay. The Rust
program has `--force-direct`. The Python one has no such switch, but takes an empty
`--transit-helper`. The [16 observations](bridges/wormhole-direct-v1.json) were the same in
three runs. The columns say which program was told to use no relay.

| | Nobody | Only Rust | Only Python | Both |
| --- | --- | --- | --- | --- |
| A direct path exists | Direct. The relay was contacted too | Direct. The relay was contacted when Python received | Direct. The relay was contacted too | Direct, no contact |
| No direct path | **The file went over the relay** | Nothing arrived. The relay was contacted | **The file went over the relay** | Nothing arrived, no contact |

So an adapter that promises a direct route must tell both programs. If it controls one end
only, `--force-direct` on the Rust program keeps the file off the relay, but the relay can
still see that the other one is there. The empty `--transit-helper` alone promises nothing:
that program then uses the relay that the other one names.

This ran on loopback, where only the Python program could be reached. It says nothing about
firewalls or real networks.

## On Windows

[A fourth runner](../../../interop/studies/wormhole_windows.py) used the unchanged Python
program 0.25.0 at both ends, through the [host](../../../interop/local/adapter.py), on
Windows 11 on 2026-12-28. There is no sandbox there, so everything listens on `127.0.0.1`
only and uses a local mailbox and relay. The
[four observations](bridges/wormhole-windows-v1.json) were the same in three runs. An
upload was `acknowledged` and a fetch `received` with the right bytes. A stop by the host
while the sender waited gave `unconfirmed`, in both directions. The Rust program was not
tried on Windows.

## Changed on the way

[A fifth runner](../../../interop/studies/wormhole_corrupt.py) stood before the relay and
changed one byte of a 1 MB file, without the host. In both directions, both programs failed.
The [two observations](bridges/wormhole-corrupt-v1.json) were the same in three runs. The
Rust receiver again left a part of the file **under its final name**, and the Python receiver
under another name.

## Rebuilding a folder

A folder arrives as one file: a zip from the Python sender, a tar from the Rust one.
[`wormhole_folder.py`](../../../interop/studies/wormhole_folder.py) turns that file into a
folder. It uses the standard library alone, and a host would call it after its own checks.

```python
made = rebuild(received, "zip", destination, "bundle", max_bytes=..., max_entries=...)
```

| Risk | What it does |
| --- | --- |
| A path that leaves the folder | Refuses `..`, a leading `/`, a drive, `\` and every name that PeerDrop refuses on Windows. It makes no links, and refuses links and devices in the archive |
| Two entries for one file | Refuses the archive. Case and Unicode form do not count, so it is the same on every system |
| A name that is taken | Takes `bundle (2)`. It never replaces a file or a folder |
| Too much | `max_bytes` counts what is written, whatever the archive claims. `max_entries` counts files and folders |
| A cut archive | Refuses a zip or a tar that has no end |
| A stop or any error | Publishes nothing and removes its `.wormhole-` folder |

A host that is killed leaves that `.wormhole-` folder behind. The module does not check free
space, and does not keep permissions or times. It trusts that no other program changes the
destination while it works. Call it only after the transfer ended well: a cut file can
arrive under its final name.

[A sixth runner](../../../interop/studies/wormhole_rebuild.py) sent a folder with a nested
file, a name that is not ASCII and an empty folder between the two programs, then rebuilt
what arrived. The [two observations](bridges/wormhole-folder-v1.json) were the same in three
runs: all files and the empty folder came back, seven cut copies of each archive were
refused, and a stop during the rebuild left nothing. The module runs after the programs and
is not part of the sample host, which takes items of 64 KiB at most. Offline tests cover the
refusals in the table. No trial rebuilt an archive on Windows from a real program.

## The Rust crate

[`peerdrop-wormhole`](../../../crates/peerdrop-wormhole/README.md) speaks the protocol itself, so an
app needs no helper and no installed program.
[A runner](../../../interop/studies/wormhole_crate.py) put it against the unchanged Python program
0.25.0 on Windows 11 on 2026-12-30 (UTC), over loopback, with a local mailbox and relay
([18 observations](bridges/wormhole-crate-v1.json)).

| Trial | What the runner checked |
| --- | --- |
| A file, an empty file and a folder, both ways, through the relay and direct | Every byte and name matched, both programs ended well, and the crate named the route it was told to use. The folder has a level inside it and an empty file |
| The real program says no | The send is `declined` and nothing is written |
| A wrong code | The receive fails with "the code is wrong" and nothing is written |
| Either side stops a 400 MB file halfway, both ways | Neither side calls it done. The crate leaves no part of the file. The real receiver leaves one under a temporary or final name |

An earlier version gave the files of a folder no permissions. The Python program copies those
from the archive, so on Linux or macOS nobody could have read what arrived. The runner checks for it. Waft up to 0.19.0
sends its folders that way.

On the same day one generated 6 MB file went each way between the crate and the released
[wormhole-william 1.0.8](https://github.com/psanford/wormhole-william/releases/tag/v1.0.8) for
Windows, by hand, on one computer. They met on the public mailbox server and connected directly.
Both files matched.

The crate also received a generated folder of 6.8 GB from the unchanged Python program, by a direct
connection on one Windows computer. It held one file of 2.2 GB, one of 4.3 GB and three small ones, and
every SHA-256 matched. The example program's own limit of 1 GB was raised for that run.

Someone on the same network can keep a direct connection from working. They cannot read the files.

Not tried: the Rust program, Linux, macOS, two computers and the public transit relay.

### The command

`peerdrop wormhole` uses the crate. On 2026-12-30 (UTC) it met the same Python program 0.25.0 on one Windows 11 computer, with generated files:

| Trial | What was checked |
| --- | --- |
| A file, an empty file and a folder, both ways, over loopback with a local mailbox and relay, with `--direct` and without | Every byte and name matched. The command said `acknowledged` or `arrived`, and `path` was direct each time |
| The real program says no | `user_declined`, nothing written |
| A wrong code | `code_wrong`, nothing written |
| The real program is killed during 400 MB, both ways | `connection_lost`. The command leaves no part of the file |
| One 16 KB file each way over the public mailbox server | Both matched, over a direct connection |

The [independent app trial](#from-an-independent-app) below also ran the command on Linux
through the loopback relay. Not tried with the command: two computers and macOS.

## From an independent app

The [example app](../../../interop/python/examples/wormhole_app.py) uses only the released
`peerdrop 0.3.2` program and its documented JSON output. It uses no Waft, no study helper and
no crate. It shows the code on `send`, prompts for a typed code and passes it with `--code -`
on `receive`, offers `cancel` on its input while a transfer runs, and maps the final JSON to
what is confirmed and what is not. Its [offline test](../../../interop/python/tests/test_wormhole_app.py)
uses a fake program and no network:

```sh
uv run --frozen --project interop/python pytest -q -W error interop/python/tests/test_wormhole_app.py
```

A runner outside this repository drove the unchanged app on 2026-12-31 (UTC) inside the
study's isolated Linux network namespace (`bwrap --unshare-net`, only `lo`), with the pinned
Python 0.25.0 program, mailbox 0.8.0 and transit relay 0.5.0 on `127.0.0.1`. It used the Linux
`x86_64-unknown-linux-gnu` release archives after checking their published `.sha256` files
(binary SHA-256 `7797afdff1e9344c771112f21f7255cf3b723a5d0197504192d6b968b08ab672` for
0.3.2 and `fb944c893abbed134e553049ab06bbe0e616b03599762955f7e0301bb8d796ce` for 0.3.1)
with CPython 3.13.18 and the [33 pinned wheels](../../../interop/studies/wormhole-requirements.txt).
Each trial used a fresh temporary `PEERDROP_HOME` and generated files. The test program typed
every code and every `cancel` through the app's input as a person would; no person typed one.

| Trial | What the runner checked |
| --- | --- |
| App sends a file and a folder | The app showed the code; the test program gave it to Python 0.25.0. A 16,640-byte file and a four-file folder (nested, non-ASCII name, empty file) matched. The app said confirmed and no PeerDrop receipt. The path was the loopback relay; both exited 0. |
| App receives a file and a folder | Python 0.25.0 sent; the test program typed its code at the app's prompt. The same bytes and names arrived. The app said confirmed and saved. The path was the loopback relay; both exited 0. |
| Wrong code | The test program typed a wrong code at the app's prompt. The app refused with `code_wrong`, exited 3 and wrote nothing. The Python sender exited 1. |
| Cancel a send during 256 MB | After progress, the test program typed `cancel` on the app's input. The app signalled peerdrop, exited 7 and said cancelled, not confirmed. The Python receiver exited 1 and left one partial file. |
| Cancel a receive during 256 MB | After progress, the test program typed `cancel` on the app's input. The app exited 7 and said cancelled, nothing published. The destination was empty; the temporary home held only empty `say/`, `transfers/` and `wormhole/` folders. The Python sender exited 1. |
| Roll back to 0.3.1 | The same unchanged app ran with 0.3.1 for send and receive. Before prompting or starting anything it called `peerdrop describe --brief wormhole`, saw no Wormhole commands and exited 2 with `refused: ... Nothing was started.` Sentinel files in the temporary home and destination, and a missing new inbox, were unchanged. The same refusal left state unchanged with the 0.3.1 Windows archive. |

`acknowledged` from a send is only the other program's word, not a PeerDrop receipt. `arrived`
from a receive is checked files in the folder. A cancel on the sending side cannot confirm what
the other side kept. The app does not retry or start a second offer.

To roll back, keep the app unchanged and put the prior `peerdrop` binary back. Its first call
is `peerdrop describe --brief wormhole`; 0.3.1 answers with `ok:false`, `reason:"usage"` and
`there is no command wormhole`, so the app exits 2 before prompting, before reading a code,
and before creating a destination or home file. A Wormhole code makes no PeerDrop native job,
so nothing is left to reconcile; restore a reviewed 0.3.2 before new transfers.

Limits:

- No person typed a code; a program supplied the codes on the app's input. One computer and one
  Linux system under WSL 2 were used. No Windows live transfer, real network, public server,
  mobile or firewall was tried.
- The 0.3.2 command has no `--relay-only` or `--no-listen` option, so `--relay` still opens a
  direct listener. On Windows a probe with loopback `--server` and `--relay` still reported a
  direct path at this PC's LAN address (`path.direct`), so the live trials used the isolated
  network namespace. This option is what the app would need for loopback-only use on Windows.
- Cancellation uses SIGINT on Linux. On Windows the example kills the process tree, so it
  cannot show the CLI's final JSON and says not confirmed; only the offline fake checks that
  path on Windows.
- The folder was four files, one nested, with a non-ASCII name and an empty file. Empty folders
  and file times do not cross (as the command documents). No large successful transfer was
  tried.
- After these trials the app learned to name what was saved when a receive stops partway, and to
  count saved files the reply does not list. Only the offline test covers that.
- Rollback used 0.3.1, which has no Wormhole commands. It was not tried with a build that keeps
  the commands but changes their output or route.

## What still needs a person

- **Code entry by a person.** The released command takes a typed code through `--code -`, and
  the example app prompts for it. In the trials a program typed the code through the app's
  input; no person has typed one yet. `peerdrop-adapter/1` still carries no code across the
  host, so somebody has to decide whether a helper or its application asks for it.
- **A released public helper.** Publishing is the owner's step. The helper in this study is
  a test fixture.
- **An outside app's sign-off.** The example app passed the trials and rollback above, but it
  was written for this study and no separate product has adopted it or reviewed its security.
- **Real networks,** a public relay, firewalls and mobile.

To try code entry by hand, make the [Windows lab](#reproduce) and go into the `lab` folder
in four terminals. The first two run the services, the third sends a folder, and the fourth
asks you to type the code that the third shows.

```sh
Scripts/twist wormhole-mailbox --port=tcp:4000:interface=127.0.0.1
Scripts/twist transitrelay --port=tcp:4001:interface=127.0.0.1
Scripts/wormhole --relay-url ws://127.0.0.1:4000/v1 --transit-helper tcp:127.0.0.1:4001 send ../docs/bindings
Scripts/wormhole --relay-url ws://127.0.0.1:4000/v1 --transit-helper tcp:127.0.0.1:4001 receive
```

## Differences from Waft

The source inventory uses Waft revision `2b5c9163f48a`.
These are requirements for a future replacement. The trial measured the smaller
scope above.

| Area | Behaviour to preserve or make explicit |
| --- | --- |
| Selection | The [carrier](https://github.com/Today20092/waft/blob/2b5c9163f48ab8d43f824c2f5d2a0ec04331e499/crates/waft-core/src/transfer/carrier/wormhole.rs#L12-L57) reports a code, waiting, progress and a final outcome. Keep the app in control of display and selection. |
| Code and service selection | Waft [parses typed codes and URIs](https://github.com/Today20092/waft/blob/2b5c9163f48ab8d43f824c2f5d2a0ec04331e499/crates/waft-core/src/wormhole/mod.rs#L104-L182) and restricts server overrides. The trial uses generated codes and fixed local addresses only. Never forward an unreviewed URL. |
| Mailbox | [Allocation and join](https://github.com/Today20092/waft/blob/2b5c9163f48ab8d43f824c2f5d2a0ec04331e499/crates/waft-core/src/wormhole/mailbox.rs#L26-L93) bound the service wait, frames and pending messages. Require a bounded wait and cleanup when the user stops. |
| Transit | Waft [tries direct TCP before the relay](https://github.com/Today20092/waft/blob/2b5c9163f48ab8d43f824c2f5d2a0ec04331e499/crates/waft-core/src/wormhole/transit.rs#L1-L43). An implementation must enforce the chosen route before sending. [Above](#when-it-has-to-be-direct) is how the two programs do that. No trial used a public relay. |
| File and receipt | [Offer acceptance and final digest acknowledgement](https://github.com/Today20092/waft/blob/2b5c9163f48ab8d43f824c2f5d2a0ec04331e499/crates/waft-core/src/wormhole/mod.rs#L345-L418) are separate. Preserve that distinction if either program exits early. |
| Folder | [Above](#rebuilding-a-folder) rebuilds one after it arrived. Waft [streams ZIP data](https://github.com/Today20092/waft/blob/2b5c9163f48ab8d43f824c2f5d2a0ec04331e499/crates/waft-core/src/wormhole/zip.rs#L1-L46) and has a [separate receive path](https://github.com/Today20092/waft/blob/2b5c9163f48ab8d43f824c2f5d2a0ec04331e499/crates/waft-core/src/wormhole/mod.rs#L705-L816). Test limits, storage failure and safe publication before enabling extraction. The Rust peer may [send a tar](https://github.com/magic-wormhole/magic-wormhole.rs/blob/0.8.1/src/transfer/v1.rs#L329-L347) or [keep a ZIP](https://github.com/magic-wormhole/magic-wormhole.rs/blob/0.8.1/src/transfer/v1.rs#L438-L454). |

## Versions, licences and release boundary

- Use the [MIT protocol documents](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/main/LICENSE)
  and [classic file transfer](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/main/file-transfer-protocol.md)
  for a clean implementation. Waft describes its [existing implementation and platform scope](https://github.com/Today20092/waft/blob/2b5c9163f48ab8d43f824c2f5d2a0ec04331e499/crates/waft-core/src/wormhole/mod.rs#L4-L11).
- The [Python CLI 0.25.0](https://github.com/magic-wormhole/magic-wormhole/blob/0.25.0/LICENSE),
  [mailbox 0.8.0](https://github.com/magic-wormhole/magic-wormhole-mailbox-server/blob/0.8.0/LICENSE)
  and [transit relay 0.5.0](https://github.com/magic-wormhole/magic-wormhole-transit-relay/blob/0.5.0/LICENSE)
  list MIT. The [33 pinned wheels](../../../interop/studies/wormhole-requirements.txt)
  are a disposable test environment. Review dependencies and preserve required notices
  before distributing anything.
- The [Rust CLI 0.8.1](https://github.com/magic-wormhole/magic-wormhole.rs/releases/tag/0.8.1)
  [inherits](https://github.com/magic-wormhole/magic-wormhole.rs/blob/0.8.1/cli/Cargo.toml#L11)
  [EUPL-1.2](https://github.com/magic-wormhole/magic-wormhole.rs/blob/0.8.1/Cargo.toml#L16).
  It runs separately as an independently installed test peer. No upstream binary or
  implementation is included here. This test does not clear bundling or linking.

Before retiring the existing adapter, publish the helper and host versions, audit
the service and permission boundaries and repeat these cases in a separate app
without Waft. Test actual code entry, transit on real networks, mobile support,
folder publication and recovery. Retain the prior reviewed
package and its configuration. Revoke the new selection and restore the prior
one if checks fail. Reconcile pending jobs before asking for fresh consent.
Keep this work outside the v2 release gate.

## Reproduce

Use [the recorded source](https://github.com/Today20092/peerdrop/tree/8128f03a7c0a3f4c4a9b84bb4cdf8d08d5884be6/interop)
to reproduce the editor, driver and package digests. Later versions add
`--help` to those programs. A new package digest needs its own review.

The [offline tests](../../../interop/python/tests/test_wormhole_study.py)
validate the recorded outcomes and check the file reader with generated archives.
They require no Wormhole clients.

```sh
uv run --frozen --project interop/python pytest -q -W error interop/python/tests/test_wormhole_study.py \
    interop/python/tests/test_wormhole_folder.py
```

For the live trial use Linux x86-64 with glibc, bubblewrap, aria2, uv and CPython 3.13.
The setup downloads the tools. Run from the repository root. If namespaces or
a checked asset are unavailable, stop. Never substitute the public services.

```sh
set -eu
umask 077
lab=$(mktemp -d)
uv venv --python 3.13 "$lab/env"
uv pip install --python "$lab/env/bin/python" --only-binary :all: --require-hashes \
    -r interop/studies/wormhole-requirements.txt
uv pip check --python "$lab/env/bin/python"
aria2c -q -d "$lab" -o peer.tgz --timeout=15 --max-tries=2 \
    --checksum=sha-256=bc5f2491fa483237a7f2b194b1083a21c47b76513a72695dc8cefd55602db1a4 \
    https://github.com/magic-wormhole/magic-wormhole.rs/releases/download/0.8.1/magic-wormhole-cli-x86_64-unknown-linux-gnu.tgz
tar -xOzf "$lab/peer.tgz" -- wormhole-rs > "$lab/wormhole-rs"
chmod 700 "$lab/wormhole-rs"
STUDY_VENV="$lab/env" sh interop/studies/isolated.sh wormhole "$lab/wormhole-rs" > "$lab/result.json"
```

For the other runners, run the last line with `wormhole_stop`, `wormhole_direct`,
`wormhole_corrupt` or `wormhole_rebuild` in place of `wormhole`.

On Windows, from the repository root:

```sh
uv venv --python 3.13 lab
uv pip install --python lab/Scripts/python.exe --only-binary :all: magic-wormhole==0.25.0 \
    magic-wormhole-mailbox-server==0.8.0 magic-wormhole-transit-relay==0.5.0
python -I interop/studies/wormhole_windows.py lab
cargo build -p peerdrop-wormhole --example wormhole
python -I interop/studies/wormhole_crate.py target/debug/examples/wormhole.exe lab
```

Compare `observations` and the binary and package digests with the checked-in
record. The date and Python patch level may differ. Remove the temporary
directory after the comparison. A timeout, missing case, mismatched pin or
nonzero runner exit leaves the trial incomplete.
