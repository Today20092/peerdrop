# Reusing what a peer sent before (#38)

A receiver can start a file with a copy of one that the **same** peer sent into the same folder before. This can avoid sending unchanged bytes. [§9.6 of the specification](../protocol/peerdrop-v2.md#96-reusing-what-a-peer-sent-before) has the rules. The Rust library does it when `FolderOptions::reuse` is on. The command exposes [`--experimental-reuse`](../commands.md#send-fewer-bytes). Both default to off.

**Decision: ship it as an experiment that is off by default. Do not turn it on by default, and do not add a hint on the wire, until #34 has measured it on real networks.** It needs no change on the wire. Loopback shows that it works and what it saves. It does not show what its round trips cost on a slow link (see [What #34 must measure](#what-34-must-measure)).

## How it works

On the sending side, the Rust library checks the current file before
offering a root hash. A matching name, length and modification time can
locate a cached tree. They cannot prove its contents. If the hash differs,
the library rebuilds the tree once. The [same-timestamp transfer test](../../crates/peerdrop/tests/v2_ranges.rs)
changes the first byte, restores the timestamp and verifies that the
receiver saves both versions. Verifying only the last group would miss
this change.

1. **The note.** When a file from a peer gets its own path as its name, the receiver writes a note in `.peerdrop-reuse` in that folder. The note's name is a keyed hash of the peer's id and the path. The key is random, one for each folder, and is kept in the file `key` beside the notes: the notes are of no use without the folder, and whoever can read one can read the other. The folder, the key and the notes are for this user only (`peerdrop::owner_only`). A note holds the file's BLAKE3 digest, length and modification time, and no names. Notes are deleted after 30 days.
2. **The copy.** The receiver looks for a note for this peer and path. If the saved length or modification time changed, it skips the file. Otherwise it hashes the bytes while copying them into a separate draft. Only after the digest matches the note can the draft become the new partial file. A failed or interrupted copy cannot serve as a recovery prefix. A second note prevents another delivery from using the same base while the partial file is held.
3. **The check.** The copy is a partial file, and the existing recovery code takes it:
   - **With `bao_ranges` and an offered `blake3`**, the receiver walks the new tree. It accepts a group of bytes only if its hash matches the trusted tree. The first request asks for the last group, whose proof gives the hashes along its path. For a single large mismatch beside matching subtrees, the next request asks for **both ends** of the mismatch together. This finds edits near the start without another round trip per level. The receiver asks for whole mismatches of at most 16 groups (256 KiB), and for all the mismatches when several differ and nothing matches. After six probing rounds it requests the remaining differences in full. [Measured example](transfer-performance.md#updated-files).
   - **Without `blake3`:** the copy is a mode 0 partial file (§7.2). An exact copy costs the 32-byte digest, and a copy whose start changed is sent again from `0`.

Every byte that counts is checked against the root of the new item before the file gets its name. The messages are those of v2. A Python or other peer that sends ranges serves this receiver with no change.

## Security

The sender sees which ranges the receiver asks for. So the receiver must never ask based on a file that the sender does not already know. These rules keep it to the sender's own earlier deliveries:

| Rule | Test (`crates/peerdrop/tests/v2_ranges.rs`, unless noted) |
| --- | --- |
| Another peer's delivery is never a base | `what_another_peer_sent_is_never_reused`: peer B sends the file that peer A saved. Every group is sent |
| A file that no peer sent is never read | `a_file_that_no_peer_sent_is_never_read`: an identical file that the person put there. Every group is sent, also the next time |
| A base changed since it was saved is not used | `a_file_changed_here_since_is_not_reused`: one byte changed by the person. Every group is sent, and the right file is saved |
| A base touched since it was saved is not even read | `folder.rs`: `a_saved_file_touched_since_is_not_read`. Only its time changed. No copy is made |
| Bytes that are reused are checked against the new root | `v2::pieces::tests`: an edited copy, the same file, an unrelated file. Only groups that hash to the new tree count |
| An unrelated file costs two looks, not one for each level of the tree | `v2::pieces::tests::an_unrelated_file_costs_little_more_than_the_whole`: at most 2 looks and 2 reads of the copy |
| Without `blake3`, a changed copy is sent again | `without_a_digest_a_changed_file_still_arrives_as_sent` (mode 0) |
| A much smaller file at the same path | `a_much_smaller_file_at_the_same_path_arrives_as_sent`; `folder.rs`: `an_offer_much_smaller_than_the_saved_file_copies_its_size` |
| Off unless turned on | `without_the_option_nothing_is_reused` |
| A peer cannot fill the disk with copies | `folder.rs`: `a_saved_file_is_copied_once_while_its_copy_waits`. Four offers of the same file, each cancelled, make one copy |
| A peer cannot reach the notes | An offered path that starts with `.peerdrop-reuse` is refused, as `.peerdrop-partial` is, and makes no partial file even with a note for it (`folder.rs`: `a_path_among_the_notes_is_neither_saved_nor_reused`) |
| Nobody else can read the notes or tell whose they are | `folder.rs`: `the_notes_tell_nobody_else_what_was_saved`. Private folder and files; names differ between folders |

**A base that changes while it is reused:** the receiver hashes exactly the bytes that it copies, so a change during the copy gives another digest and the copy is dropped. After the copy, the original is no longer read: only the private copy in `.peerdrop-partial` is used, and the tree check catches any change there. The tests cover a change made before the copy. They do not cover one made during it, because no hook can stop the copy halfway.

**What the sender learns:**
- **Out of scope:** nothing. The receiver looks for one note, whose name holds the sender's id. It opens no file unless such a note exists, so another peer's offer does no extra work and asks for the same ranges. The bytes in the table below confirm this (`other-peer` = `full`). The times there differ by less than the spread between rounds. This is no proof that a timing signal cannot exist.
- **In scope:** the sender can tell that the receiver uses a copy: the first attempt of a new delivery asks with an offset or with ranges. It learns whether the receiver still keeps an unchanged copy of the file that it sent earlier, and which parts of its new file differ from it. It knew both files already. A file that the person changed since has another length or time, so it is not read: the time before the requests does not show its size.

- **Not tested:** timing through a relay or a real network, and whether a sender could find out from timing whether a note exists for its own earlier delivery under a changed file. Such a sender learns only that its own file was changed or removed.

## Results

One Windows 11 PC, internal SSD (C:), release build, loopback only. This is not a real network: #34 is still to come. A file of 256 MiB of random bytes, 3 rounds. "Bytes" counts the UDP bytes that both nodes sent, including the handshake, proofs and messages. The time runs from `connect` to the result. It does not include the sender's digest, which `Outboards` reads once beforehand.

```text
cargo bench -p peerdrop --bench reuse -- [--mib 256] [--rounds 3]
```

| Case | What is sent | Bytes (median) | Time, ms (min–max) |
| --- | --- | ---: | ---: |
| `full` | The file, to a receiver without it | 263.5 MiB | 3139–4438 |
| `full-1mib` | 1 MiB changed, reuse off | 263.5 MiB | 3337–4316 |
| `full-10pct` | 10% changed, reuse off | 263.4 MiB | 3769–6042 |
| `full-50pct` | 50% changed, reuse off | 263.5 MiB | 3631–3823 |
| `same` | The same file again, a new delivery | 0.07 MiB | 627–4472 |
| `same-mode0` | The same, without `blake3` (mode 0) | 0.02 MiB | 831–862 |
| `edit-1mib` | 1 MiB changed in the middle | 1.69 MiB | 1073–1431 |
| `edit-10pct` | 25.6 MiB changed | 29.9 MiB | 1308–2105 |
| `edit-50pct` | 128 MiB changed | 131.8 MiB | 2645–3100 |
| `unrelated` | Other bytes, same peer and path | 263.5 MiB | 3741–4577 |
| `other-peer` | The same file from another peer | 263.5 MiB | 2919–4602 |

- **Bytes:** an exact copy costs the last group and its proof, or only the digest in mode 0. An edit costs what changed, plus 3–17% for proofs, probes and the parts around it that the 6th probe asks for whole. For the 1 MiB edit the extra is 0.69 MiB. That edit costs 0.64% of the full transfer. A file that differs everywhere costs what a whole file does.

- **Time:** with reuse it is faster, or the same within the spread at 50%. When little changed, the receiver's copy and hash of the base (256 MiB read, written and hashed) take most of the time. On loopback the network is about as fast as the disk, so the time saved is small. On a real link the time saved grows with the bytes.
- The control cases vary by up to 2× between rounds. Other processes ran on the PC, so treat the times as rough.

## One-byte changes on loopback

**Keep reuse opt-in.** A one-byte overwrite cost 0.073 MiB on the wire.
Inserting one byte at the start shifted every fixed group and cost as much
traffic as a whole file. Unrelated data gave no saving either. Keep whole
transfers available. Defer automatic selection until device and network
measurements can account for the extra read of the local copy.

Run `cargo bench --locked -p peerdrop --bench reuse -- --mib 32 --rounds 6`.
On 26 December 2026 the optimized Windows loopback run completed 108 of 108
deliveries. Each had a receipt and one additional file matching the source
digest. A separate control run preceded the six rounds. The two receivers
kept the same original 32 MiB file. Each round alternated which ran first.
The insertion makes the result one byte longer.

Values are medians (minimum–maximum) for six trials. With six observations
the nearest-rank p95 is the maximum. UDP counts both directions, including
proofs. Time runs from dial through receipt. Useful rate divides the file
size by the median time with reuse. Source preparation and the independent
readback are outside the timer.

| Change | UDP MiB off | UDP MiB on | ms off | ms on | MiB/s on |
| --- | --- | --- | --- | --- | --- |
| Same bytes | 32.97 (32.953–32.978) | 0.039 (0.039–0.04) | 387.5 (330–690) | 129.5 (102–185) | 247.1 |
| Overwrite byte 0 | 32.959 (32.956–32.969) | 0.073 (0.073–0.074) | 376.5 (324–537) | 158.5 (147–321) | 201.9 |
| Insert a byte at 0 | 32.968 (32.951–32.982) | 32.98 (32.953–32.982) | 374.5 (335–725) | 511 (428–967) | 62.6 |
| Overwrite the middle MiB | 32.968 (32.953–32.993) | 1.106 (1.105–1.141) | 511 (363–774) | 198.5 (168–421) | 161.2 |
| Overwrite half | 32.966 (32.956–32.984) | 16.529 (16.525–16.572) | 373 (326–384) | 341 (290–366) | 93.8 |
| Unrelated bytes | 32.963 (32.956–32.966) | 32.963 (32.957–32.976) | 358.5 (326–787) | 434.5 (415–696) | 73.6 |

The workstation was shared. Timings often overlap, so these results support
a traffic decision only. A separate 32 MiB profiling round on the SSD
sampled a peak working set of 121 MiB and at least 16.7 CPU seconds, 11.4 in
the kernel. Windows counted 2.51 GB of process reads, including setup,
verification, cached reads and socket I/O. That counter cannot isolate
physical disk reads. No energy meter or separate network was available.
The [recovery benchmark](recovery.md) counts logical rereads during retries.

## What #34 must measure

- **Round trips.** Each probe waits for one range before it looks again. A changed part costs at most 7 looks: the first and 6 probes. Each look reads the parts that still differ, and after the last one these are asked for whole. A file that differs everywhere costs 2 looks. On loopback
 this costs milliseconds. On a WAN or relay path with 100 ms or more per round trip, measure an edited 1 GiB and 50 GiB file with reuse on and off. If the rounds cost more than the bytes save, a hint on the wire, such as one message that asks for the whole outboard (0.39% of the file), would replace them. That would be `x-content-reuse` on the wire.
- **The copy.** The receiver reads, writes and hashes the whole base before it asks for anything. Measure this on a hard disk and on a slow USB disk against the transfer time on a LAN, where the copy can cost more than it saves.
- **Timing between peers** on a real network, to confirm that another peer's offer takes the same time whether or not a copy is there.

Then decide whether to turn reuse on by default.
