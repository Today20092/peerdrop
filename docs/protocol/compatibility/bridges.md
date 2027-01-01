# External protocol evidence

[Version 1 targets](bridges/targets.json) pin the upstream CLI releases and the directions exercised
in a loopback lab. Select the external protocol and direction explicitly. Keep identity, grants,
consent and results separate on each leg. Never fall back from a native refusal to a bridge.

The [Magic Wormhole study](wormhole.md) records a separate, explicitly selected
helper. It tests an external transfer without opening a native session.

| Target and protocol | Both directions to test | Positive external evidence | What remains unknown |
| --- | --- | --- | --- |
| [LocalSend 1.19.1](https://github.com/localsend/localsend/tree/e81861cbb444a423a86262b2731c917ba7ed2eaf), [v2.2 specification](https://github.com/localsend/protocol/blob/62bd3406ec80d62f2ed46269cdc06c4dcc391083/README.md#4-file-transfer) | App uploads to adapter, adapter uploads to app | HTTPS LAN request accepted for each selected file. Record whether the optional SHA-256 was checked. | A reply alone cannot show an independent byte check or durable publication. |
| [sendme 0.37.3](https://github.com/n0-computer/sendme/tree/265c1e3cb77606b35a707fc8de70cd59785ac41f), [iroh-blobs 0.103.1](https://github.com/n0-computer/sendme/blob/265c1e3cb77606b35a707fc8de70cd59785ac41f/Cargo.toml#L24) | App fetches a collection, adapter fetches a collection | Check the collection and every exported file at the recipient. | Providing a ticket, seeing a connection or serving bytes cannot show final storage at the recipient. |

- **LocalSend.** Follow the [fingerprint rules](https://github.com/localsend/protocol/blob/62bd3406ec80d62f2ed46269cdc06c4dcc391083/README.md#2-fingerprint).
  HTTPS uses the certificate digest. HTTP uses a generated value and is outside this test profile.
  [Preparation](https://github.com/localsend/protocol/blob/62bd3406ec80d62f2ed46269cdc06c4dcc391083/README.md#L151-L249)
  may omit a checksum. A supplied checksum that disagrees should give 422. Keep an absent
  checksum distinct from a successful comparison. Record session cancellation separately.
  Version 3 diagrams and browser download routes are outside this matrix.
- **sendme.** Even [a single file is a collection](https://github.com/n0-computer/sendme/blob/265c1e3cb77606b35a707fc8de70cd59785ac41f/src/main.rs#L372-L382).
  The [provider uses the blobs ALPN and HashSeq ticket](https://github.com/n0-computer/sendme/blob/265c1e3cb77606b35a707fc8de70cd59785ac41f/src/main.rs#L730-L755).
  Test [export](https://github.com/n0-computer/sendme/blob/265c1e3cb77606b35a707fc8de70cd59785ac41f/src/main.rs#L491-L509)
  separately. Sharing iroh with PeerDrop establishes no native session.

[The offline checker](../../../interop/python/tests/test_bridge_results.py) consumes synthetic
observations only. Run `uv run --frozen --project interop/python pytest -q interop/python/tests/test_bridge_results.py`.
A supported pin means the checker understands that observation. It gives no upstream pass.
Keep unsupported versions, cancellation, mismatches and missing acknowledgements visible.
Do not promote any external result to a PeerDrop `saved` receipt or merge it with [pair evidence](pairs.md).

The website shows the progress of each bridge. When a step is finished, raise `done` in
[how-it-works.ts](../../../site/src/data/how-it-works.ts) in the same pull request.

## The sendme crate and the command

On 2026-12-29 [`peerdrop-sendme`](../../../crates/peerdrop-sendme/README.md) received from the unmodified
sendme 0.37.3 for Windows, whose download matched the SHA-256 that GitHub shows. Both ran on one Windows 11 PC,
with relays disabled and a ticket of addresses only. A folder with a 200,000,000-byte file, an empty file and a
name with `ö` and `&` arrived with its folders, and every SHA-256 matched. It took 6 seconds with a debug build.
Version 0.1.0 was released [on crates.io](https://crates.io/crates/peerdrop-sendme/0.1.0) on 2026-12-30.

On 2026-12-30 `peerdrop sendme receive`, built from the source, received a folder with a 20 MiB file and a
small one from the same sendme release on another Windows PC. Both SHA-256 values matched, and it took about a
second. The ticket (`--ticket-type relay`) held one of the public relays and no address: with `--direct` the
command ended with `relay_not_allowed`. The PCs met over that relay and then connected directly, over a VPN that
both are in, so this does not show that files arrive over a relay.

The same day the crate, built from the source for 0.1.1, sent to the unmodified `sendme receive` 0.37.3. The bytes and
names were the same each time:

| What happened | What the crate said |
| --- | --- |
| On one PC without a relay: folders of 600 MB and 1.5 GB, with an empty file, two equal files and a name with `ö` and `&` | `sent` |
| The 600 MB folder, with sendme killed after 74 to 167 MB and started again half a minute later (four times) | `Unproven` three times. Once sendme fetched all of it again, and it was `sent` |
| Between two Windows PCs, a folder with a 200 MB file and an empty one, by a ticket with a public relay and addresses. It took about 4 seconds, over a direct connection | `sent` |
| On one PC without a relay: a folder with a 60 MB and an empty file, 54 times | `sent` each time |

Those 54 runs came after a fix. Before it about one in five whole deliveries was not seen as whole, because sendme
leaves as soon as it has the last byte. With the fixed code 600 MB was `sent`, and a killed and resumed one was
`Unproven`. The run between two PCs in this table and the one with 1.5 GB are older than the fix.

Later that day the sender was fixed again: it could refuse a receiver that came back, and could miss the
acknowledgement of a whole file ([#389](https://github.com/Today20092/peerdrop/issues/389)). The fixed code sent to the
unmodified sendme 0.37.3 for Linux, whose download matched the SHA-256 that GitHub shows. Both ran on one Ubuntu PC without
a relay, and every file was the same afterwards:

| What happened | What the crate said |
| --- | --- |
| A folder with a 60 MiB and an empty file, 15 times, three at once | `sent` each time |
| A folder with a 500 MiB and an empty file, stopped with Ctrl-C after 60 MiB and started again 0.2 seconds later | `Unproven` |
| The same, but killed, and started again 32 seconds later | `Unproven` |

On one PC, `peerdrop sendme send`, built from the source, sent a folder with a 60 MB file, an empty one and a name
with `ö` and `&` to the same `sendme receive`: once by a ticket with a public relay, and once with `--direct`. Both
ended as `sent`, over a direct connection, and the bytes were the same. Between two Windows PCs the same command sent a
folder with a 200 MB file by a ticket with a public relay and addresses. It took 8 seconds, over a direct connection, it
ended as `sent`, and every SHA-256 matched.

Files also arrive over a relay. For this check the crate's sender had no direct network at all, on the same PC as
`sendme receive`, so every byte crossed one of iroh's public relays. Folders of 100 KB, 1 MB and 3 MB arrived the same
at the same time, each `sent`, in 6, 23 and 65 seconds. The relay limits the rate: that is about 45 KB per second.
10 MB did not arrive within the 80 seconds that sendme got (three times).

These runs of the command and over a relay are older than the second fix.

On 2026-12-31 `peerdrop sendme send` and `peerdrop sendme receive` ran against each other between two computers, a
Windows 11 PC and an Ubuntu 26.04 PC on one home network. Both were release builds of `a06abf1e`, so newer than both
fixes. A folder with 22 generated files, one of 200 MiB, 20 of about 1 KB and an empty one, went once in each direction:

| Direction | Sender | Receiver | Receiver took | Path |
| --- | --- | --- | ---: | --- |
| Windows to Ubuntu | `sent`, exit code 0 | `arrived`, exit code 0 | 4.7 s | Direct, local network |
| Ubuntu to Windows | `sent`, exit code 0 | `arrived`, exit code 0 | 2.6 s | Direct, local network |

Every name and SHA-256 was the same. The ticket went from one computer to the other as a file. No firewall rule was
added. This does not show a transfer between two networks or over a relay.

Not checked: macOS.

### DashBeam desktop by manual ticket

On 2027-01-01 the unmodified [DashBeam 0.7.4 desktop release](https://github.com/tonyantony300/dashbeam/releases/tag/v0.7.4)
and the PeerDrop command built from `578d778e` ran on one Ubuntu 24.04 GitHub runner. The Linux amd64
`.deb` matched GitHub's SHA-256. The [trial](https://github.com/Today20092/peerdrop/actions/runs/53158923157/job/164614807362)
drove the window on a virtual display and passed each ticket through a private file. PeerDrop used `--direct`
both ways. Every relative path and SHA-256 matched at the receiver.

| Direction | One generated file (65,792 bytes) | Folder with two files (27 and 27,359 bytes), one nested |
| --- | --- | --- |
| DashBeam to `peerdrop sendme receive` | `arrived`, exit 0 | `arrived`, exit 0 |
| `peerdrop sendme send` to DashBeam | `sent`, exit 0 | `sent`, exit 0 |

With DashBeam sending a generated 4 MiB file, the trial interrupted two receives after PeerDrop had written
256 KiB. Ctrl-C at PeerDrop gave `cancelled` (exit 7). Killing DashBeam gave `connection_lost` (exit 6)
after 30 seconds. A truncated DashBeam ticket gave `ticket_damaged` (exit 2). All three left no files in
the inbox, including partial files.

`sent` alone cannot prove that DashBeam saved the files. This trial did not test separate computers or relayed transfers.

## The AlterSend crate

On 1 January 2027, [the unreleased Rust adapter](../../../crates/peerdrop-altersend/README.md)
exchanged files directly with the unmodified AlterSend 2.2.0 transfer worklet under Node 26
on one Linux computer. [Repeat the test](../../../interop/altersend/README.md) with its
pinned source and private five-node DHT. Only loopback was available for this exchange.
The worklet initialized its device identity as the app does. With this setup
the receiver at `39d3af5` failed during proof. It passed after the adapter
started ignoring unrelated control messages such as `recognition`.
The released desktop and phone apps have not been tested.

| Case | What passed |
| --- | --- |
| Rust hosts, AlterSend joins | Two concurrent `downloadFiles` calls, both proofs, four drive acknowledgements and matching SHA-256 for each file |
| AlterSend hosts, Rust joins | Both proofs, four download receipts and matching SHA-256 for each file |
| Different code | No connection in five seconds |
| Rust cancels or AlterSend cuts the connection | After partial progress on an 8 MiB file, the worklet reported the right cause and published no file |

Each offer held 0, 65,536, 65,537 and 4,194,321 bytes in separate files. The test compared
hashes outside the protocol. AlterSend supplies none, so a receiver cannot tell if the sender
sent the wrong bytes of the right size. The sender reports at most `Received`.

In a separate Linux [Patchbay](../../../interop/patchbay/) experiment, each peer
had its own simulated IPv4 home router and the private DHT ran on a third network.
The trial driver used the lab's bootstrap address and a 30-second search.
The baseline omitted device identity to isolate the network test. The other
runs enabled it. A pass required direct transfer, receipts and matching hashes
for all four files.

| Build | Rust NAT / worklet NAT | Rust sends | Rust receives |
| --- | --- | --- | --- |
| `39d3af5` baseline | Moderate / moderate | Passed | `NoDirectPath` |
| `f3e209c` with published peeroxide 1.8.3 | Moderate / moderate | Passed | `NoDirectPath` |
| Local experiment with patched peeroxide | Moderate / moderate | Passed | Passed |
| Same local experiment | Random port / moderate | `NoDirectPath` | `NoDirectPath` |

Only the experiment used peeroxide's active hole punching. It added a local
option to refuse a host's relay request before dialing that relay. Published
1.8.3 has no such switch, so the adapter keeps its direct dial and can fail
to receive between two homes. The experimental change is outside the crate.

[The earlier two-home trial](https://github.com/Today20092/peerdrop/issues/561)
used a separate trial program with peeroxide 1.8.3 and the tagged source under Node on
two Windows computers. All 20 transfers connected directly over the public DHT with
relays disabled, ten each way. Each used a fresh code and 65,553 random bytes.
Every SHA-256 matched. That trial used a different dial path. It establishes neither
public-network reachability for this crate nor speed, mobile support or success behind
random-port NATs. The crate has no relay fallback.

## The LocalSend crate and the command

[`peerdrop-localsend`](../../../crates/peerdrop-localsend/README.md) speaks LocalSend 2.1, and `peerdrop localsend` uses it. It is chosen by name and opens no native session. What LocalSend answers is told as `acknowledged`, never `saved`. The checks of 2026-12-30 used the unmodified LocalSend 1.19.1 command line program and generated files, on one Windows 11 PC over loopback:

| Direction | What happened | Result |
| --- | --- | --- |
| `localsend send` → LocalSend | Accepted | A folder with 30 MB, an empty file and a name with `ö` and `&`. Every byte the same. This LocalSend program drops the folders of what it receives |
| The same | Declined | `user_declined`, and no file there |
| The same | Cancelled by PeerDrop during 1.5 GB | `cancelled`. The two small files that had arrived stay there |
| The same | Cancelled in LocalSend during 1.5 GB | LocalSend stopped its display, but took and kept every file and answered OK. So `acknowledged` is right |
| LocalSend → `localsend receive` | Accepted | Every byte the same, folders kept |
| The same | Declined | No file |
| The same | Cancelled by either side during 1.5 GB | `cancelled`. No file and no part of one |
| The same | `send --to` of LocalSend stopped with Ctrl+C | It says nothing and the connection drops: `items_failed`. No file and no part of one |

[A model of the receiver's rules](../../../crates/peerdrop-localsend/src/oracle.rs) checks 60 random histories of offers, uploads and cancels, also hostile ones. It noticed all 15 faults that were planted in the receiver.

An earlier version of this adapter, with other code, also passed on a home network: 200 MB from Windows to Linux, and 50 MB to the LocalSend 1.19.1 phone app on Android, accepted once and declined once.

Not checked yet with this crate: two devices, the phone and desktop apps, and a PIN with the real app, as its command line program has none.

## Loopback evidence for #172

On 2026-12-26 the [isolated runner](../../../interop/studies/isolated.sh) exercised the
unmodified x86-64 Linux CLIs on Ubuntu 26.04.1. The adapter on the other end is test code.
It accepts only generated files in a private temporary filesystem. A fresh network namespace
has just loopback. This tests application interoperability separately from LAN discovery,
reachability, an installed app's trust settings and durable storage.

### Files crossing both protocols

The [test adapters](../../../interop/studies/bridge.py) connect each external program to the
[PeerDrop 0.1.0 release](https://github.com/Today20092/peerdrop/releases/tag/v0.1.0).
Each direction uses a temporary inbox and two separate transfers. Both sides of the
native transfer require `local_only`, a checked identity and a fresh offer. The script
answers prompts for these specific generated files only. The external leg has its own
protocol and decision. Neither of these test adapters
ships with PeerDrop.

| Direction exercised | How we checked the last destination |
| --- | --- |
| LocalSend → test adapter → PeerDrop | The adapter staged the actual HTTPS body. The receiving CLI confirmed `saved` and all 16,640 bytes matched. A separate recipient declined and wrote nothing despite the earlier HTTP 200. |
| PeerDrop → test adapter → LocalSend | The adapter read the file saved by its local CLI and uploaded those bytes with SHA-256. All 16,640 bytes matched in LocalSend's destination. A separate decline there left the destination empty. The native receipt applies only to the adapter's inbox. |
| sendme → test adapter → PeerDrop | The adapter selected three verified exports from two collections. Three fresh offers saved 768, 5 and 1,024 matching bytes respectively. This checks individual files. Folder layout and a collection-wide receipt are outside this trial. |
| PeerDrop → test adapter → sendme | Added 2026-12-27. The adapter offered the 768 bytes it saved by its local CLI as a new collection. The unmodified `sendme receive` exported all of them. The native receipt applies only to the adapter's inbox. |

For the [website progress table](../../../site/src/data/how-it-works.ts), “Lab adapter built”
requires a verified file across both protocols. “Tested both ways” requires it in both
directions. A test of one leg, a synthetic reply or two apps using iroh cannot meet either
condition on its own. No release or real-network compatibility is implied.

### Checks on the external leg alone

| Direction | Observed | Limit |
| --- | --- | --- |
| [Upload to LocalSend](../../../interop/studies/localsend.py) | Registered over TLS, waited for the verified interactive prompt, then chose once for each offer. Matched 16,640 bytes with SHA-256 present and absent. A conflict preserved the existing file and saved a distinct copy. A bad digest gave 422. Decline gave 403. Cancel after preparation gave 200. A body cut off halfway published nothing. Those four left no file. Plain HTTP and TLS without a client certificate were refused. | The lab scripted the prompt only for the fixture. No pairing or permission carries over to a second offer. |
| Upload from LocalSend | Direct IP, register, prepare, upload. The CLI omitted SHA-256. The receiver compared all 16,640 bytes itself. The CLI stopped on simulated 401 and 429. On a simulated upload 422 it sent cancel for that session. Interrupted after the bytes and before the reply, it sent no cancel. With nothing listening it exited with an error. It sent the file to a receiver whose announced fingerprint did not match its certificate. | The lab supplied the three statuses. It did not exercise a PIN, rate limiter or radio. |
| [Fetch from sendme](../../../interop/studies/sendme.py) | A single file and a nested collection. Stopped a read then fetched again. Verified the root, metadata and every BLAKE3 digest before exclusive creation, compared the exports, refused an existing destination and rejected truncated, changed or trailing data. | The reader accepts exactly two known manifests, one whole chunk per blob, 4,096 response bytes at most. No range proofs or general extraction. |
| [Fetch by sendme](../../../interop/studies/sendme.py) | A single file and a nested collection exported with matching bytes. A corrupt or truncated response, a cancel halfway and an unavailable provider exported nothing. A taken name stayed as it was, but the files before it were exported. | The provider answers the two requests this release makes, for blobs of one chunk. It is no general blobs provider. |

#### LocalSend trust, PIN and limits

The receiver serves HTTPS only and requires a client certificate. With `send --to`, the sender
knows an address and no identity. It takes the fingerprint from the certificate that answers and
ignores the one in the reply, so the first contact is
[trust on first use](https://github.com/localsend/localsend/blob/e81861cbb444a423a86262b2731c917ba7ed2eaf/packages/core/src/http/client/server_cert_verifier.rs).
Neither side has PeerDrop's mutual authentication by way of this. An adapter that uploads must
compare the certificate with a fingerprint its user chose.

The release's command line receiver has
[no PIN setting](https://github.com/localsend/localsend/blob/e81861cbb444a423a86262b2731c917ba7ed2eaf/cli/src/app/mod.rs),
so a real PIN check and the 429 after wrong PINs remain untested. They need the desktop or phone app.

The fixture uses fresh certificates, pins the other leaf and requires TLS 1.3. On the CLI
side [initial discovery](https://github.com/localsend/localsend/blob/e81861cbb444a423a86262b2731c917ba7ed2eaf/packages/core/src/http/client/server_cert_verifier.rs#L58-L63)
can precede learning the fingerprint. The [upload client](https://github.com/localsend/localsend/blob/e81861cbb444a423a86262b2731c917ba7ed2eaf/cli/src/send_task.rs#L90-L167)
checks the selected HTTPS fingerprint. Its PIN-required response terminates the attempt.
The [receiver](https://github.com/localsend/localsend/blob/e81861cbb444a423a86262b2731c917ba7ed2eaf/cli/src/app/receive.rs)
distinguishes a certificate-backed peer from a self-reported identifier. None of these decisions
authorizes the same party in PeerDrop. HTTP, browser modes, v3 and subnet probing stay out.
The release's [multicast interface filter](https://github.com/localsend/localsend/blob/e81861cbb444a423a86262b2731c917ba7ed2eaf/packages/core/src/util/interface.rs#L89-L104)
excludes loopback. Direct registration here cannot prove automatic discovery on a LAN.

`sendme receive` takes a ticket as an argument only, and other processes can read an argument. The
lab starts the unmodified release with a placeholder. Before its first instruction, it writes the
ticket from a pipe into the new stack and points the argument there. The command line that the
kernel shows keeps the placeholder, and the fixture checks that. This needs Linux on x86-64 and
the right to trace a child. It is a lab method. A shipped adapter needs sendme to read a ticket
from a file or standard input.

The policy before this handoff is a loopback-only provider address, no relay and
`--relay disabled`. The adapter cannot switch off the release's own lookup and publishing
services, so it cannot promise a local route on a normal network. Only the lab's network
namespace does. A failed or cancelled receive leaves its `.sendme-recv-*` store, which the adapter
removes.

The sendme reader reads the [BlobTicket](https://github.com/n0-computer/iroh-blobs/blob/v0.103.1/src/ticket.rs)
through a pipe and permits only the fixed loopback addresses, no relay and HashSeq.
It uses the [blobs ALPN and GetRequest::all](https://github.com/n0-computer/iroh-blobs/blob/v0.103.1/src/protocol.rs)
and checks the [collection metadata](https://github.com/n0-computer/iroh-blobs/blob/v0.103.1/src/format/collection.rs)
against locally chosen names. This is a narrow reader built with Python iroh 2.0.0 and blake3.
It neither implements the full blobs protocol nor establishes compatibility with any other iroh app.

### Repeat on Linux

Get the Linux x86-64 archives from the [LocalSend release](https://github.com/localsend/localsend/releases/tag/v1.19.1),
[sendme release](https://github.com/n0-computer/sendme/releases/tag/v0.37.3) and
[PeerDrop release](https://github.com/Today20092/peerdrop/releases/tag/v0.1.0).
Compare archive SHA-256 with the [pins](bridges/targets.json) before extraction.
The runner checks the extracted binaries again. Use Bubblewrap with network namespaces,
OpenSSL 3 and Python 3.12 or newer. The sendme reader and both bridge tests use the repository Python environment.
No daemon, personal config, PIN, invitation or real file is needed.

```sh
uv sync --frozen --project interop/python
sh interop/studies/isolated.sh localsend /path/to/localsend-cli
sh interop/studies/isolated.sh sendme /path/to/sendme
sh interop/studies/isolated.sh bridge localsend /path/to/localsend-cli /path/to/peerdrop
sh interop/studies/isolated.sh bridge sendme /path/to/sendme /path/to/peerdrop
uv run --frozen --project interop/python pytest -q interop/python/tests/test_study_lab.py -W error
```

On Ubuntu under WSL 2 set the sysctl given in [local programs](local-programs.md#run-again-on-the-current-contract).
The 2026-12-27 runs used Ubuntu 26.04 on kernel 6.18.58.1 under WSL 2, the three pinned archives
and PeerDrop's `main` at `64df092c` for the test code.

The SHA-256 values below identify generated payloads. The byte checks are local observations.

| Bytes | SHA-256 |
| ---: | --- |
| 16,640 | `ac408b2d25fdc63ca6ec8ceb53aede838af7542394f13a2dc638361ecab4bc03` |
| 768 | `f3a25aa93aa2fbba28d79260535bbd6a5eb0fc1c24a8b0f04e12b484c1dfe363` |
| 5 | `a7937b64b8caa58f03721bb6bacf5c78cb235febe0e70b1b84cd99541461a08e` |
| 1,024 | `785b0751fc2c53dc14a4ce3d800e69ef9ce1009eb327ccf458afe09c242c26c9` |

### Windows

On 29 December 2026 UTC, the x86-64 releases ran in disposable Windows Sandbox guests with
networking disabled. Only loopback was available. Each leg used generated files and a fresh
recipient. The test drove the LocalSend prompt in a private terminal. It used the
[sendme reader](../../../interop/studies/sendme.py) and the [native trial](../../../interop/studies/handoff.py)
from `80173495`. The PeerDrop command and library sources matched `8ed5309d`.

| Order | What the fixture verified |
| --- | --- |
| LocalSend 1.19.1 to PeerDrop | A LocalSend receiver accepted one 1 MiB file. One PeerDrop recipient saved those bytes and another declined them. |
| PeerDrop to LocalSend | A native recipient saved a fresh 1 MiB file. A LocalSend receiver accepted those bytes. A separate refusal left its inbox empty. |
| sendme 0.37.3 to PeerDrop | The reader cancelled a stream and retried each collection. Three separate native offers saved the 768, 5 and 1,024 byte files. |

Each result belongs to one transfer. The fixture compared the saved bytes locally. With no
receiver, the LocalSend sender exited with code 1. The Windows test did not run `sendme receive`
because the command takes the ticket as an argument. It did not exercise discovery, pairing,
the PIN prompt or the [sample host](../../bindings/local-adapters.md).

The LocalSend executable needs the Visual C++ runtime. It failed to start in the clean
guest. The test used Microsoft's signed `vcruntime140.dll` 14.52.37029.0 beside the program.

| Windows x86-64 download | SHA-256 |
| --- | --- |
| [LocalSend CLI executable](https://github.com/localsend/localsend/releases/tag/v1.19.1) | `c71f51513174a3063fc29ad442b644816636131ac00ab0adb85beae131994c45` |
| [sendme archive](https://github.com/n0-computer/sendme/releases/tag/v0.37.3) | `7df6a301323ec5c39036054cbaec9ba5791a46bc00587773adb03d50973accce` |

The sample host passes handles but does not isolate the network. Keep these trials in a
disposable guest with networking disabled. Both apps can contact other devices.

- LocalSend binds its server to
  [every interface](https://github.com/localsend/localsend/blob/e81861cbb444a423a86262b2731c917ba7ed2eaf/packages/core/src/http/server/mod.rs)
  and announces itself by multicast.
- sendme 0.37.3 starts iroh 1.7.0 with the `N0` preset, which publishes to and resolves from a
  public service, also with `--relay disabled`.

Keep public adapters deferred. The lab enforces isolation outside the apps. It cannot certify
a route policy on a normal network. A live adapter still needs preflight for lookups and relays,
explicit consent on each leg, safe storage, quarantine, limits, cleanup after interruption and
separate results for external acceptance and verified local storage. Never run the lab against
a supplied ticket, live network or real inbox.
