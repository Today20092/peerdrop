# Sources and storage of your own

An app can send from and save to something that is not a file on disk: a pipe, a document provider of a phone, an object in a cloud. In the Rust library a sender implements `Source`, and a receiver implements `Destination` and `ItemWriter` ([`receive.rs`](../../crates/peerdrop/src/receive.rs)). This page says what each side has to provide and what the other peer hears when it cannot. The tests in [`v2_storage_contract.rs`](../../crates/peerdrop/tests/v2_storage_contract.rs) run a source and a store that touch no disk.

## What a source can do

| Your source | Give | Then |
| --- | --- | --- |
| Can be read once, and nobody knows its length (a pipe, a generated stream) | `v2::from_reader` | It goes on one stream. A retry has nothing to read, so it needs a new source |
| Has a known length and can be opened again | `Item::size`, and `Source::new`, whose function opens a new reader each time | A retry can go on from a part that the receiver kept, after the sender reads up to there to check it |
| Can also be read from any place, and its BLAKE3 digest is known | `Item::blake3`, and `Source::with_parts` | A receiver that keeps parts asks only for the ranges that it lacks |

Only an expected digest from before the read detects a same-size replacement during that read. The stream checksum verifies the bytes that came over the connection. It cannot tell whether the app selected those bytes earlier.

The [opaque selection example](../../crates/peerdrop/tests/v2_storage_contract.rs) uses a private slot. The app passes `Source::new` a closure that reopens the selection. The peer gets only the display path, size and digest. Clearing the slot revokes future opens. An open reader pins its own immutable bytes. With a provider, hold the permission for the same lifetime as the reader. If access can end mid-read, return a read error. Never reopen by a display name. A single-use stream needs a new selection after a crash.

## What a store can do

| Question | You answer with | If you can't |
| --- | --- | --- |
| Is there room? | `prepare`, before anything is accepted | Return a `DeclineReason`, such as `StorageFull`. The offer is declined and nothing is sent |
| What is left of an earlier attempt? | `partial` | Return `None`. The file starts again from 0 |
| Can parts come in any order? | `parts` | Keep the default, `None`. The file comes from its start to its end |
| Is the file kept? | the status that `commit` returns | See below |

**Tell the peer what works.** Return `false` from `Host::keeps_parts` or connect with `Session::open_without_storage` to omit pause and ranges. An intact prefix on disk still works without either feature ([§7.2](../protocol/peerdrop-v2.md#72-mode-0-a-whole-file-or-its-rest)). Return `None` from `partial` for a download or evicted part. Refuse the transfer if access is gone. On reconnect, verify the same peer, delivery and selected destination before reusing anything. Check a missing receipt before risking a second copy. A changed source needs a fresh decision. See [recovery tests](../../crates/peerdrop/tests/v2_recovery.rs).

Reserve room for the selected items in `prepare` and release the reservation with the destination. For unknown lengths enforce a byte budget on each write. A short provider write must consume the remainder or fail. A full disk can still reject a reserved write. Keep staged bytes private and separate from published files. Use the SDK folder for local path checks, collision handling and quarantine. A provider should allocate its own object IDs and keep its publication inside the selected root.

## Handed over is not saved

`write` returning `Ok` says only that you took the bytes. What `commit` returns is what the sender's person reads:

| `commit` returns | Return it when | The sender sees |
| --- | --- | --- |
| `Status::Saved` | Your storage keeps the file, and your app can open it again | `SendEnd::Saved` |
| `Status::Received` | You gave every byte to something that you cannot look into, such as a browser download or a share sheet | `SendEnd::Received` |
| `ItemResult::failed` with a reason | The last flush, close or rename failed | `SendEnd::Failed`, though every byte arrived |

## Backpressure

Write as slowly as you need to. While a `write` waits, the library reads no more of that file, and the sender's source is not read either. The window of one stream is 2 MiB, and both sides hold a few chunks of 256 KiB.

Measured on 26 December 2026 over loopback on one Windows 11 PC, debug build, both peers in one process:

| | Made ahead of a store that takes nothing | The most ahead while it ran | Limit in the test |
| --- | --- | --- | --- |
| One stream of 20 MiB and unknown length | 2.25 MiB | 2.5 MiB | 4 MiB |
| Seven files of 5 MiB, four at once | 9 MiB | 12.5 MiB | 16 MiB |

A receiver gives up on a sender that sends nothing for 60 s. It does not limit your `write`, so give your own calls a deadline.

## Who lets go of what

- A completed operation consumes each writer with one of `commit`, `keep` and `discard`. Dropping the host future can skip all three. Release the handle once in `Drop` and reclaim abandoned staging on the next open. Process death can skip destructors too.
- Flush and close before publishing. A provider that commits a batch together must return any final error from `Destination::finish`. That error overrides successful item results. Record the intended final name with `Intent` before making a file visible, or a crash there can leave its outcome unknown.
- **A cancel waits for a `write` that has begun.** The sender stops at once, and `discard` comes when that `write` returns. One that never returns holds the transfer open.
- `keep` comes when the connection is lost and the file has a known length. A store that cannot resume deletes the part there.
- The reader of a source is dropped when its stream ends, for whatever reason.
- If permission to a file is taken away while it is written, return an error from `write`. The item fails, and the others go on.

## Platforms

| Storage | Where it stands |
| --- | --- |
| Files and folders | `Folder` in the library. It keeps parts, checks paths and never overwrites |
| Memory, pipes and generated streams | The tests of this page |
| Browser, private file system and downloads | [The web page](../../interop/web/README.md#what-it-keeps): `Saved` with the first, `Received` with the second |
| Android document providers (SAF) | Not built. A persisted permission can be revoked at any time, and not every provider can seek |
| iOS documents and photos | Not built. Access to a picked document is scoped, and has to be started and ended |
| App-managed encrypted files | Hold the app's reader for a single open. Advertise ranges only for independently readable parts. Finish the provider's own commit before claiming a save. No built-in adapter |
| Opt-in cloud objects | Ask separately for provider network access, pin the object version and check the provider's final result. A PeerDrop route policy governs peer traffic only. No built-in adapter |

For a wrapper, keep each reader, writer and outstanding callback alive until its last operation drains. The side that opened the provider owns release. Copy only a bounded chunk across the language boundary and await space before reading more. A disconnected host gets no implied save. See [use it from another language](../bindings.md). The examples exercise local peers. Physical phone providers and cloud services remain unmeasured.
