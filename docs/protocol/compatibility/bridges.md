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
protocol and decision. Neither adapter ships with PeerDrop.

| Direction exercised | How we checked the last destination |
| --- | --- |
| LocalSend → test adapter → PeerDrop | The adapter staged the actual HTTPS body. The receiving CLI confirmed `saved` and all 16,640 bytes matched. A separate recipient declined and wrote nothing despite the earlier HTTP 200. |
| PeerDrop → test adapter → LocalSend | The adapter read the file saved by its local CLI and uploaded those bytes with SHA-256. All 16,640 bytes matched in LocalSend's destination. A separate decline there left the destination empty. The native receipt applies only to the adapter's inbox. |
| sendme → test adapter → PeerDrop | The adapter selected three verified exports from two collections. Three fresh offers saved 768, 5 and 1,024 matching bytes respectively. This checks individual files. Folder layout and a collection-wide receipt are outside this trial. |

For the [website progress table](../../../site/src/data/how-it-works.ts), “Lab adapter built”
requires a verified file across both protocols. “Tested both ways” requires it in both
directions. A test of one leg, a synthetic reply or two apps using iroh cannot meet either
condition on its own. No release or real-network compatibility is implied.

### Checks on the external leg alone

| Direction | Observed | Limit |
| --- | --- | --- |
| [Upload to LocalSend](../../../interop/studies/localsend.py) | Registered over TLS, waited for the verified interactive prompt, then chose once for each offer. Matched 16,640 bytes with SHA-256 present and absent. A conflict preserved the existing file and saved a distinct copy. A bad digest gave 422. Decline gave 403. Cancel after preparation gave 200. Those three left no file. | The lab scripted the prompt only for the fixture. No pairing or permission carries over to a second offer. |
| Upload from LocalSend | Direct IP, register, prepare, upload. The CLI omitted SHA-256. The receiver compared all 16,640 bytes itself. The CLI stopped on simulated 401 and 429. On a simulated upload 422 it sent cancel for that session. | The lab supplied these three responses. It did not exercise a configured PIN, rate limiter or radio. |
| [Fetch from sendme](../../../interop/studies/sendme.py) | A single file and a nested collection. Stopped a read then fetched again. Verified the root, metadata and every BLAKE3 digest before exclusive creation, compared the exports, refused an existing destination and rejected truncated, changed or trailing data. | The reader accepts exactly two known manifests, one whole chunk per blob, 4,096 response bytes at most. No range proofs or general extraction. |
| Fetch by sendme | **Blocked.** Its [receive command](https://github.com/n0-computer/sendme/blob/265c1e3cb77606b35a707fc8de70cd59785ac41f/src/main.rs) accepts the ticket as a positional argument. | Require a file, pipe or in-process receiver before attempting this direction. A successful provider test says nothing about that export. |

The fixture uses fresh certificates, pins the other leaf and requires TLS 1.3. On the CLI
side [initial discovery](https://github.com/localsend/localsend/blob/e81861cbb444a423a86262b2731c917ba7ed2eaf/packages/core/src/http/client/server_cert_verifier.rs#L58-L63)
can precede learning the fingerprint. The [upload client](https://github.com/localsend/localsend/blob/e81861cbb444a423a86262b2731c917ba7ed2eaf/cli/src/send_task.rs#L90-L167)
checks the selected HTTPS fingerprint. Its PIN-required response terminates the attempt.
The [receiver](https://github.com/localsend/localsend/blob/e81861cbb444a423a86262b2731c917ba7ed2eaf/cli/src/app/receive.rs)
distinguishes a certificate-backed peer from a self-reported identifier. None of these decisions
authorizes the same party in PeerDrop. HTTP, browser modes, v3 and subnet probing stay out.
The release's [multicast interface filter](https://github.com/localsend/localsend/blob/e81861cbb444a423a86262b2731c917ba7ed2eaf/packages/core/src/util/interface.rs#L89-L104)
excludes loopback. Direct registration here cannot prove automatic discovery on a LAN.

The sendme fixture reads the [BlobTicket](https://github.com/n0-computer/iroh-blobs/blob/v0.103.1/src/ticket.rs)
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

The SHA-256 values below identify generated payloads. The byte checks are local observations.

| Bytes | SHA-256 |
| ---: | --- |
| 16,640 | `ac408b2d25fdc63ca6ec8ceb53aede838af7542394f13a2dc638361ecab4bc03` |
| 768 | `f3a25aa93aa2fbba28d79260535bbd6a5eb0fc1c24a8b0f04e12b484c1dfe363` |
| 5 | `a7937b64b8caa58f03721bb6bacf5c78cb235febe0e70b1b84cd99541461a08e` |
| 1,024 | `785b0751fc2c53dc14a4ce3d800e69ef9ce1009eb327ccf458afe09c242c26c9` |

Keep public adapters deferred. The lab enforces isolation outside the apps. It cannot certify
a route policy on a normal network. A live adapter still needs preflight for lookups and relays,
explicit consent on each leg, safe storage, quarantine, limits, cleanup after interruption and
separate results for external acceptance and verified local storage. Never run the lab against
a supplied ticket, live network or real inbox.
