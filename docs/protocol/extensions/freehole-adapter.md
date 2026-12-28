# Should PeerDrop import files that FreeHole shared over Freenet?

**Recommendation for [#248](https://github.com/Today20092/peerdrop/issues/248): defer. Do not build
the adapter now.** A read-only import cannot be enforced, and the issue says to stop in that case.
This page is a source review from 27 December 2026. Nobody installed or ran FreeHole or Freenet, and
nothing here contacted the Freenet network.

[Freenet](https://freenet.org/about/news/freenet-1-0/) is a network of nodes that keep shared data
for each other. [FreeHole](https://github.com/scobru/freehole) is a file-sharing program on it. A
sender publishes encrypted pieces and a list of them (the manifest), then gives the recipient a
secret code. The hope is that the recipient can get the file after the sender is gone.

## Why the import cannot be read-only

| Upload during a download | Can PeerDrop turn it off? |
| --- | --- |
| FreeHole [publishes again each piece that it failed to get](https://github.com/scobru/freehole/blob/7d727cc9f23b38269d10dea6a3e5f8507560e17a/web/src/shared/freenet.js#L1088-L1112) | **Not through a supported option.** [`receiveViaFreenet`](https://github.com/scobru/freehole/blob/7d727cc9f23b38269d10dea6a3e5f8507560e17a/web/src/shared/freenet.js#L894-L897) takes only the code and two status callbacks. |
| The Freenet node [starts to host what its user reads](https://github.com/freenet/freenet-core/blob/7907b3fce6199ba730b3f6558a6d8de9dae454c9/docs/design/demand-driven-hosting.md#L13-L19), and serves it to other nodes | **No.** We found no setting for a node that reads without hosting. FreeHole also [subscribes to the manifest](https://github.com/scobru/freehole/blob/7d727cc9f23b38269d10dea6a3e5f8507560e17a/web/src/shared/freenet.js#L571-L577) by default. |

A helper could block the first upload in two ways. It could replace FreeHole's connection object
through [a hook made for tests](https://github.com/scobru/freehole/blob/7d727cc9f23b38269d10dea6a3e5f8507560e17a/web/src/shared/freenet.js#L56-L61),
or use a reader of its own that sends only read requests. The first is a filter inside the same
process, not a permission boundary. The second is new code for a foreign format. Neither stops the
node from hosting.

## What the host can and cannot control

The [draft helper interface](../../bindings/local-adapters.md) would run one `fetch` helper, chosen
by name. The [local program work under #185](../../bindings/stdio.md) drives PeerDrop itself and
adds no way to call FreeHole.

| Need | Today | Before an adapter could exist |
| --- | --- | --- |
| Give the code privately | The host sends one control line, with [no field for a secret](../../bindings/local-adapters.md#speak-to-the-host) | A new interface version with a read-only pipe for the code, made after approval. Never an argument, an environment variable, a file or the clipboard. |
| Keep the code out of logs | FreeHole puts the code [in an error message](https://github.com/scobru/freehole/blob/7d727cc9f23b38269d10dea6a3e5f8507560e17a/web/src/shared/freenet.js#L912-L915) and in status events | The helper forwards no library text. It returns only the interface's fixed states. |
| Approve unknown metadata | The sample host [needs each size and digest before it starts](../../../interop/local/adapter.py). FreeHole learns name and size from the manifest and [goes straight on](https://github.com/scobru/freehole/blob/7d727cc9f23b38269d10dea6a3e5f8507560e17a/web/src/shared/freenet.js#L937-L950). | Two steps: `inspect`, then a new approval, then `fetch`. `inspect` already contacts Freenet, so it needs consent too. |
| Bound the download | The draft allows 64 KiB per item. FreeHole has no receive limit and holds the whole file in memory. Its [100 MiB limit](https://github.com/scobru/freehole/blob/7d727cc9f23b38269d10dea6a3e5f8507560e17a/src/index.js#L51) is on the command's send only. | Cap the declared size, the piece count and the received bytes before each read |
| Keep the destination | The command [writes its own file](https://github.com/scobru/freehole/blob/7d727cc9f23b38269d10dea6a3e5f8507560e17a/src/index.js#L355-L376) in the current folder | Call the library. The helper writes to the host's pipe, and only the host picks the path. |
| Cancel | The library takes no cancel signal | End the helper's processes. The node may finish requests that it already has. |

Do not wrap the `freehole` command. Its receive code is an
[argument](https://github.com/scobru/freehole/blob/7d727cc9f23b38269d10dea6a3e5f8507560e17a/src/index.js#L493),
it [copies a new code to the clipboard](https://github.com/scobru/freehole/blob/7d727cc9f23b38269d10dea6a3e5f8507560e17a/src/index.js#L191)
and it writes the file itself.

## Selection, route and permission

These are conditions for any later adapter. None of them exists now.

1. **The user selects FreeHole over Freenet by name**, for this one import. A PeerDrop refusal, a
   failed dial or an unavailable relay never opens it. A link or a remote peer cannot choose it.
2. **The host checks the [route policy](../peerdrop-v2.md#5-route-policy) before it starts anything**
   ([#177](https://github.com/Today20092/peerdrop/issues/177)). Only `auto` can permit this.
   `direct_only`, `private_only` and `local_only` answer `unsupported`, with no helper and no
   request. The helper talks to a [node on `127.0.0.1:7509`](https://github.com/scobru/freehole/blob/7d727cc9f23b38269d10dea6a3e5f8507560e17a/web/src/shared/freenet.js#L77-L85),
   and the node chooses its own network paths. So PeerDrop cannot enforce a route behind it.
3. **A node that already runs has its own traffic.** A decline can promise no request for this
   import. It cannot promise that the node is silent.
4. **Repair upload is a separate permission for one job**
   ([#181](https://github.com/Today20092/peerdrop/issues/181)). Approval to import is not approval
   to publish. Hosting by the node needs its own clear statement to the user.
5. **No PeerDrop token, invitation, grant or path goes to FreeHole.** A FreeHole code grants nothing
   in PeerDrop.

## What each side can say

| State | Evidence | What it does not prove |
| --- | --- | --- |
| Published | The sender's node [accepted the pieces and the manifest](https://github.com/scobru/freehole/blob/7d727cc9f23b38269d10dea6a3e5f8507560e17a/web/src/shared/freenet.js#L850-L887) | That a copy is on another node, or that anyone can get it |
| Available | Nothing. Only a successful read shows it, at that moment. | That the file will be there later. [Hosting follows demand.](https://github.com/freenet/freenet-core/blob/7907b3fce6199ba730b3f6558a6d8de9dae454c9/docs/design/demand-driven-hosting.md#L11-L25) |
| Retrieved | Enough pieces arrived and decrypted. PeerDrop calls this `received` at most. | Who made the file, or that it is saved |
| Verified and saved | The host checked the bytes against a digest **from the sender, by another channel**, and committed the file | Anything to the sender |
| What the sender knows | Publication only. FreeHole's Freenet mode returns no receipt. | Retrieval or storage. Publication never becomes `saved`. |

FreeHole's manifest has no digest of the whole file. Each piece is encrypted and authenticated with
a key from the code, so it shows that **someone with the code** made it. Every recipient has the
code. The [channel contract](https://github.com/scobru/freehole/blob/7d727cc9f23b38269d10dea6a3e5f8507560e17a/contracts/channel/src/lib.rs#L186-L194)
keeps the newest signed manifest, so any code holder can replace it.

### Failures and second pickups

Follow [recovery #178](https://github.com/Today20092/peerdrop/issues/178): uncertainty stays
uncertainty.

| Event | Rule for the host |
| --- | --- |
| Cancel before the helper starts | `cancelled`, with certainty |
| Cancel after it starts | Stop it, show nothing as saved, keep `unconfirmed`. Cached copies cannot be called back. |
| The helper's last reply is lost | `unconfirmed`. Discard the bytes and do not retry. A new try is a new choice by the user. |
| The sender's publish reply is lost | The sender's side is uncertain. PeerDrop learns nothing from it. |
| The same code is used again | Nothing in FreeHole stops it. After the check, compare the digest with the record of earlier imports and reuse a matching file. Never store the code. |
| Same code, different content | A new delivery. Ask again. |

## Compared with what PeerDrop already has or plans

The first two rows are built. A holder is a device the user chose that keeps an encrypted copy. The
maintainer [decided on #184](https://github.com/Today20092/peerdrop/issues/184) to try that as an
optional experiment and to keep third-party storage deferred, as
[proposed ADR 0003](../../adr/0003-offline-delivery.md) recommends. FreeHole is third-party storage,
because strangers' nodes keep the copy.

| | Direct retry | Sender-hosted fetch | Agreed holder | FreeHole over Freenet |
| --- | --- | --- | --- | --- |
| Sender can be off at pickup | No | No | Yes | Perhaps. Not yet shown. |
| How long the copy lasts | While the sender keeps it | While the sender serves it | Until the agreed expiry | Unknown. Demand decides. |
| Revoke | Do not retry | Stop serving or revoke the share | Deny new pickup | None found. Published pieces cannot be withdrawn. |
| Who sees metadata | The peers and any relay | The peers and any relay | Also the holder: size, timing, parties | Unknown nodes: addresses, sizes, timing. [Freenet claims no built-in anonymity.](https://freenet.org/about/faq/) |
| Operating cost | Sender's power and bandwidth | Host's disk, uptime and bandwidth | Holder owner's disk, uptime and bandwidth | Each user runs a node that stores and serves for others |
| Who can confirm deletion | Each owner, of their own copy | Each owner, of their own copy | The holder, for its copy only | Nobody |
| What the sender learns | The recipient's result, if it arrives | The same | Hand-off, then the recipient's receipt | That it published |

No option can erase a copy that a recipient already saved.

## When to open this again

Reopen when all four are true. Any build or live trial still needs its own decision.

1. A real user needs a FreeHole file imported, and a holder or a sender-hosted fetch cannot do it.
2. FreeHole offers a supported read that never publishes, and a manifest step that waits for
   approval.
3. The maintainer accepts that a Freenet node hosts and serves what it reads, or Freenet offers a
   node that does not.
4. The helper interface can carry a secret and an approval step, after a review of its access model.

## Trial plan, for separate approval

The question: can a new receiver get the file after the sender **and its node** are gone?
FreeHole's [own live test](https://github.com/scobru/freehole/blob/7d727cc9f23b38269d10dea6a3e5f8507560e17a/test-freenet-live.js)
reads the file back in the same run, so it does not answer this.

### Pin

| Part | Pin |
| --- | --- |
| FreeHole | [`7d727cc9f23b38269d10dea6a3e5f8507560e17a`](https://github.com/scobru/freehole/tree/7d727cc9f23b38269d10dea6a3e5f8507560e17a), the newest commit on 27 December 2026 |
| `freenet-blob` | [`27d08f1b6b92ff482d95fbb6e116a3b52f5c023c`](https://github.com/scobru/freenet-blob/tree/27d08f1b6b92ff482d95fbb6e116a3b52f5c023c), from `web/yarn.lock`. The root `package.json` names no commit and has no lock file, so write one. |
| `@freenetorg/freenet-stdlib` | 0.4.0, from `web/yarn.lock` |
| Freenet node | [v1.0.0](https://github.com/freenet/freenet-core/releases/tag/v1.0.0), commit `7907b3fce6199ba730b3f6558a6d8de9dae454c9` |
| `chunk.wasm` | SHA-256 `0b0d0f19433be17d0890bd3133ca5035eed26d05ecd9352328fcaea78d680c65` |
| `wormhole_channel.wasm` | SHA-256 `0119b1c2e03484133a6ef26df757a2147071894dc232a430d98c5db0610f0090` |

### Set up

* Use one disposable Linux machine with no route to the internet. Give the gateway node, the sender
  and the receiver each a network namespace, because FreeHole's port is fixed.
* Start the gateway with `--is-gateway`, and the others with `--gateway ip:port,publickey`. Give all
  of them `--skip-load-from-network`, `--disable-auto-update`, `--telemetry-enabled=false` and empty
  `--config-dir` and `--data-dir`. Check these flags against the pinned binary first.
* Record all traffic. Stop at the first packet that tries to leave the lab.
* Make random files of 16 KiB and 1 MiB and note their SHA-256. The small file has one data piece.
  The large one has four, so it can test repair.

### Run

| Step | Pass |
| --- | --- |
| 1. Decline the import, then select it under each restricted route policy | No helper starts and the receiver sends no packet |
| 2. Publish with an unmodified sender. Stop the sender and its node. Wait 1 minute, then in new runs 1 hour and 24 hours. Fetch with a new, empty receiver. | The destination digest matches. Record what the gateway kept: a success through the gateway's copy shows only that. |
| 3. Remove one piece, with repair forbidden | The file is correct and no `put` or `update` leaves the helper. Count bytes that the receiver's node uploads anyway. |
| 4. Remove more pieces than parity can repair | A clear failure and no file |
| 5. Cancel during the download, fill the disk, and drop the helper's last reply | No visible partial file and no `saved` |
| 6. Fetch twice with the same code | One saved file |

Report success rate, time, bytes in each direction, disk use and who held the data. One success is
one observation, never a retention promise. Test PeerDrop-to-FreeHole separately before any claim of
two-way support. Report the result as foreign compatibility, apart from the native results of
[#175](https://github.com/Today20092/peerdrop/issues/175), with timings under
[#180](https://github.com/Today20092/peerdrop/issues/180). Use the pinned, one-direction-at-a-time
method of [#172](https://github.com/Today20092/peerdrop/issues/172) and
[#203](https://github.com/Today20092/peerdrop/issues/203).

## Gaps

* No delayed pickup was run. Availability, speed and practical size are unknown.
* `chunk.wasm` ships as a binary. The repository has the source of the channel contract only, and
  nobody rebuilt either file.
* Nobody checked that `freenet-stdlib` 0.4.0 works with node v1.0.0.
* We did not read all of the node's code. A way to read without hosting could exist that we missed.
* We did not review FreeHole's cryptography. The 80-bit code and the key derivation are not
  approved for PeerDrop.
* FreeHole declares the MIT license in `package.json`. We found no license file.

This study adds no release gate, service or wire capability. Relay discovery
([#108](https://github.com/Today20092/peerdrop/issues/108)) and meeting by spoken code
([#187](https://github.com/Today20092/peerdrop/issues/187)) stay separate. So does
[ADR 0001](../../adr/0001-public-transfer-api.md): an app such as Waft would get this only through a
released public interface.
