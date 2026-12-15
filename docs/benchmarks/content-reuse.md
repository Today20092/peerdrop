# Reusing what a peer sent before (#38)

A receiver can start a file with a copy of one that the **same** peer sent into the same folder before. Then only what changed crosses the network. [§9.6 of the specification](../protocol/peerdrop-v2.md#96-reusing-what-a-peer-sent-before) has the rules. The Rust library does it when `FolderOptions::reuse` is on. It is off by default, and the command has no flag for it yet.

**Decision: ship it as an experiment that is off by default. Do not turn it on by default, and do not add a hint on the wire, until #34 has measured it on real networks.** It needs no change on the wire. Loopback shows that it works and what it saves. It does not show what its round trips cost on a slow link (see [What #34 must measure](#what-34-must-measure)).

## How it works

1. **The note.** When a file from a peer gets its own path as its name, the receiver writes a note in `.peerdrop-reuse` in that folder. The note's name is a hash of the peer's id and the path. It holds the file's BLAKE3 digest, and no names. Notes are deleted after 30 days.
2. **The copy.** The next offer of that path from that peer finds the note. The receiver copies the file to where the new item's partial file goes, and hashes the file as it copies it. If the digest is not the noted one, it deletes the copy and goes on as without it.
3. **The check.** The copy is a partial file, and the existing recovery code takes it:
   - **With `bao_ranges` and an offered `blake3`:** the receiver walks the new file's hash tree. A part whose pair it lacks counts if the bytes of the copy hash to what the pair above says. A part that differs and is larger than 16 groups (256 KiB) is probed: the receiver asks for its last group, whose proof brings the pairs below it. Then it looks again. Smaller parts that differ are asked for whole. The first probe is the file's last group, which §7.5 wants early anyway.
   - **Without `blake3`:** the copy is a mode 0 partial file (§7.2). An exact copy costs the 32-byte digest, and a copy whose start changed is sent again from `0`.

Every byte that counts is checked against the root of the new item before the file gets its name. The messages are those of v2. A Python or other peer that sends ranges serves this receiver with no change.

## Security

The sender sees which ranges the receiver asks for. So the receiver must never ask based on a file that the sender does not already know. These rules keep it to the sender's own earlier deliveries:

| Rule | Test (`crates/peerdrop/tests/v2_ranges.rs`, unless noted) |
| --- | --- |
| Another peer's delivery is never a base | `what_another_peer_sent_is_never_reused`: peer B sends the file that peer A saved. Every group is sent |
| A file that no peer sent is never read | `a_file_that_no_peer_sent_is_never_read`: an identical file that the person put there. Every group is sent, also the next time |
| A base changed since it was saved is not used | `a_file_changed_here_since_is_not_reused`: one byte changed by the person. Every group is sent, and the right file is saved |
| Bytes that are reused are checked against the new root | `v2::pieces::tests`: an edited copy, the same file, an unrelated file. Only groups that hash to the new tree count |
| Off unless turned on | `without_the_option_nothing_is_reused` |
| A peer cannot reach the notes | An offered path that starts with `.peerdrop-reuse` is refused, as `.peerdrop-partial` is (`folder.rs`, `names`) |

**A base that changes while it is reused:** the receiver hashes exactly the bytes that it copies, so a change during the copy gives another digest and the copy is dropped. After the copy, the original is no longer read: only the private copy in `.peerdrop-partial` is used, and the tree check catches any change there. The tests cover a change made before the copy. They do not cover one made during it, because no hook can stop the copy halfway.

**What the sender learns:**
- **Out of scope:** nothing. The receiver looks for one note, whose name holds the sender's id. It opens no file unless such a note exists, so another peer's offer does no extra work and asks for the same ranges. The bytes in the table below confirm this (`other-peer` = `full`). The times there differ by less than the spread between rounds. This is no proof that a timing signal cannot exist.
- **In scope:** the sender learns that the receiver still keeps the file that it sent earlier, and which parts of its new file differ from it. It knew both files already. The extra time to hash the copy is also visible to this peer only.
- **Not tested:** timing through a relay or a real network, and whether a sender could find out from timing whether a note exists for its own earlier delivery under a changed file. Such a sender learns only that its own file was changed or removed.

## Results

One Windows 11 PC, internal SSD (C:), release build, loopback only. This is not a real network: #34 is still to come. A file of 256 MiB of random bytes, 3 rounds. "Bytes" counts the UDP bytes that both nodes sent, including the handshake, proofs and messages. The time runs from `connect` to the result. It does not include the sender's digest, which `Outboards` reads once beforehand.

```text
cargo bench -p peerdrop --bench reuse -- [--mib 256] [--rounds 3]
```

| Case | What is sent | Bytes (median) | Time, ms (min–max) |
| --- | --- | ---: | ---: |
| `full` | The file, to a receiver without it | 263.5 MiB | 2503–3389 |
| `full-1mib` | 1 MiB changed, reuse off | 263.5 MiB | 3886–7409 |
| `full-10pct` | 10% changed, reuse off | 263.5 MiB | 2619–4069 |
| `full-50pct` | 50% changed, reuse off | 263.5 MiB | 2709–3427 |
| `same` | The same file again, a new delivery | 0.07 MiB | 592–817 |
| `same-mode0` | The same, without `blake3` (mode 0) | 0.02 MiB | 793–1227 |
| `edit-1mib` | 1 MiB changed in the middle | 1.19 MiB | 1153–1543 |
| `edit-10pct` | 25.6 MiB changed | 26.9 MiB | 1350–1566 |
| `edit-50pct` | 128 MiB changed | 132.2 MiB | 2506–3713 |
| `other-peer` | The same file from another peer | 263.5 MiB | 2943–5578 |

- **Bytes:** an exact copy costs the last group and its proof, or only the digest in mode 0. An edit costs what changed, plus 3–5% for proofs and probes. For the 1 MiB edit the extra is 0.19 MiB, about half of it the handshake and messages. That edit costs 0.45% of the full transfer.
- **Time:** with reuse it is faster, or the same within the spread at 50%. When little changed, the receiver's copy and hash of the base (256 MiB read, written and hashed) take most of the time. On loopback the network is about as fast as the disk, so the time saved is small. On a real link the time saved grows with the bytes.
- The control cases vary by up to 2× between rounds. Other processes ran on the PC, so treat the times as rough.

## What #34 must measure

- **Round trips.** Each probe waits for one range before it looks again. For a file of `G` groups, a changed part costs at most about `log2(G)` rounds (14 for 256 MiB, 22 for 64 GiB). On loopback this costs milliseconds. On a WAN or relay path with 100 ms or more per round trip, measure an edited 1 GiB and 50 GiB file with reuse on and off. If the rounds cost more than the bytes save, a hint on the wire, such as one message that asks for the whole outboard (0.39% of the file), would replace them. That would be `x-content-reuse` on the wire.
- **The copy.** The receiver reads, writes and hashes the whole base before it asks for anything. Measure this on a hard disk and on a slow USB disk against the transfer time on a LAN, where the copy can cost more than it saves.
- **Timing between peers** on a real network, to confirm that another peer's offer takes the same time whether or not a copy is there.

Then decide whether to turn reuse on by default.
