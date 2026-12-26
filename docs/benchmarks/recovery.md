# Recovery benchmark

This benchmark measures what an interrupted transfer costs. A sender and a receiver run as two processes on one computer. At an exact byte, the harness kills one of them or both, and starts what it killed again. The transfer then continues until the sender hears that the file arrived.

[`recovery-control.json`](recovery-control.json) holds the results from before recovery existed in v2. Issues #21, #22 and #27 compare with it. [`recovery-prefix-resume.json`](recovery-prefix-resume.json) holds the results since #21, where v2 goes on after a cut. [`recovery-bao-ranges.json`](recovery-bao-ranges.json) holds the results since #22, where v2 can also ask for the parts that are missing. [`recovery-commit-intent.json`](recovery-commit-intent.json) holds the results since #24, with the cut `named-before-noted`. All were made with the same input:

| Baseline | File | What it is |
| --- | --- | --- |
| `v1-prefix-resume` | All | v1 keeps the first part of a file, checks it, and sends the rest |
| `v2-restart-from-zero` | `recovery-control.json` | The v2 baseline of #8 sends the whole file again |
| `v2-prefix-resume` | All but `recovery-control.json` | v2 since #21. It does what v1 does. It also remembers what it saved, and checks that the sender's file is still the same |
| `v2-bao-ranges` | `recovery-bao-ranges.json`, `recovery-commit-intent.json` | v2 since #22, when the offer names the BLAKE3 digest. The receiver checks each 16 KiB group on its disk, and asks only for the groups that are missing or wrong |

## Run it

```sh
cargo bench -p peerdrop --bench recovery                                                          # show the table
cargo bench -p peerdrop --bench recovery -- --out ../../docs/benchmarks/NAME.json                 # also write a file
```

It takes about 25 minutes, because a peer that stays alive needs up to 30 seconds to notice that the other one died. `--out` starts from `crates/peerdrop`. To compare a change, write to a new file: the files that are there stay as they are.

`cargo test` runs a short version, with a smaller file and only "both killed". It checks every byte count, hash and file count.

### Large interrupted file

Run `cargo bench -p peerdrop --bench recovery -- --large --out recovery-large.json` to test one 50 GiB file over loopback. Allow at least 110 GiB free on the temporary volume. Set `TMP` and `TEMP` on Windows or `TMPDIR` on Unix to choose that volume. Cargo still builds in its usual target directory.

The harness streams the deterministic input to disk, kills both peers halfway through, damages one saved group and restarts the peers with v2 range verification. It checks that only the damaged and unfinished groups travel again (32 KiB in total), that exactly one file arrives and that its BLAKE3 digest matches. The sender and receiver peaks exclude the harness. The temporary files and outboards belong to the harness and are removed when it exits normally.

#### Apple Silicon run, 26 December 2026

The [macOS run](recovery-large-macos.json) used an optimised build of `3748a91` on the internal SSD. Both peers stopped at 25 GiB. After restart, one file arrived with the expected BLAKE3 digest and no duplicate. The peers repeated 32 KiB of payload and reread the same number of bytes from disk as in the Windows run below.

Peak RSS was 69.2 MiB for the sender and 47.1 MiB for the receiver. Recovery took 375.068 of 653.724 seconds. The build profiles and disks differed, and other builds ran concurrently, so the timings cannot establish a speed difference between platforms.

#### Windows run, 18 December 2026

The [50 GiB result](recovery-large-windows.json) used the debug harness from `562977c` on Windows x86-64. The peers shared one computer and a mechanical disk. Both stopped at 25 GiB. After restart the saved file matched its BLAKE3 digest, with no duplicate and 32 KiB of repeated payload. The sender peaked at 44.1 MiB and the receiver at 57.6 MiB.

The sender reread 50 GiB plus 32 KiB. The receiver reread 25 GiB less 16 KiB. Recovery took 3,761 seconds of the 5,323 seconds measured. This run tests recovery correctness. Disk contention and concurrent builds make these timings unsuitable for a network speed comparison.

The same Windows session ran the short recovery matrix, 100 soak cycles with seed 345 (zero partial bytes left), a 10,000-file loopback transfer, and the paging benchmark (27 MiB peak heap for 25,000 entries and 263 MiB for 250,000). In three mixed sends the small file was saved in 231, 226 and 369 ms. All files finished in 9.94, 11.90 and 11.32 seconds respectively.

On Linux, the [route tests](https://github.com/Today20092/peerdrop/actions/runs/50230123949) passed for `abbf1ce` using network namespaces. The [same-runner comparison](https://github.com/Today20092/peerdrop/actions/runs/50230123863) measured 73.69 MB/s median useful throughput against 74.07 and 70.00 MB/s on the base. This compares PeerDrop revisions. Waft still needs its own physical LAN, WAN and relay measurements.

## Results

100 MiB file, both peers killed, Windows, optimised build:

| Cut | v2 sent again, before #21 | v2 sent again | v2 read again (sender + receiver) | v2 files, before #21 | v2 files |
| --- | --- | --- | --- | --- | --- |
| `1%` | 1 MiB | 32 B | 1 + 1 MiB | 1 | 1 |
| `50%` | 50 MiB | 32 B | 50 + 50 MiB | 1 | 1 |
| `99%` | 99 MiB | 32 B | 99 + 99 MiB | 1 | 1 |
| `eof-before-save` | 100 MiB | 0 | 100 + 100 MiB | 1 | 1 |
| `named-before-noted` | – | 0 | 100 + 0 MiB | – | 1 |
| `saved-before-complete` | 100 MiB | 0 | 100 + 0 MiB | 2 | 1 |

**No cut leaves a second copy**, in v1, v2 or ranges, whichever side is killed. Before #24, a receiver that died at `named-before-noted` saved the file twice. This harness did not cut there then, so the table has no number for it.

v1 has the same numbers, but for the last two rows: there it reads nothing. It answers for a file by its name, size and time. In v2 the sender reads its file again, because a file can change and keep all three ([§9.4](../protocol/peerdrop-v2.md#94-deliveries-and-retries)).

### With ranges

The same file, both peers killed. "Control" is `v2-restart-from-zero`. It has no damaged case: it sends the whole file again whatever is on the disk.

| Cut | Sent again: control | Prefix | Ranges | Read again (sender + receiver): control | Prefix | Ranges |
| --- | --- | --- | --- | --- | --- | --- |
| `1%` | 1 MiB | 32 B | 16 KiB | 1 + 0 MiB | 1 + 1 MiB | 100 + 1 MiB |
| `50%` | 50 MiB | 32 B | 16 KiB | 50 + 0 MiB | 50 + 50 MiB | 100 + 50 MiB |
| `99%` | 99 MiB | 32 B | 16 KiB | 99 + 0 MiB | 99 + 99 MiB | 100 + 99 MiB |
| `eof-before-save` | 100 MiB | 0 | 16 KiB | 100 + 0 MiB | 100 + 100 MiB | 100 + 100 MiB |
| `named-before-noted` | – | 0 | 0 | – | 100 + 0 MiB | 100 + 0 MiB |
| `saved-before-complete` | 100 MiB | 0 | 0 | 100 + 0 MiB | 100 + 0 MiB | 100 + 0 MiB |
| `50%-and-damaged` | – | 50 MiB | 32 KiB | – | 100 + 50 MiB | 100 + 50 MiB |

- **Damage is where ranges win.** One wrong byte costs its group of 16 KiB. The other 16 KiB here is the group that the cut left incomplete. Without ranges, the check of the whole part fails and all of it is sent again.
- **A plain cut costs a little more:** one group in place of 32 bytes.
- **The sender reads the whole file again**, because it builds the tree of hashes before it can prove a range. The harness gives it no place to keep that tree. A sender with `v2::Outboards` reads the file once, and after that only the ranges.
- These numbers are the Rust library's. The Python implementation asks for ranges only for a file of at most 4 MiB, because it hashes in pure Python at less than 1 MB/s (`peerdrop_py/v2/bao.py`). For a larger file it goes on from the end of its part, like `v2-prefix-resume`. That is enough for a reference peer.
- The tree of hashes itself is 0.39% of the file. `disk_reread_bytes` does not count reads of it. `udp_sent_bytes` does count the proofs.

The bytes that the receiver reads again are its check of the part on its disk. They never cross the network.

Each process held about 25 MiB of memory at most.

## Where it cuts

| `cut` | State at the cut |
| --- | --- |
| `1%`, `50%`, `99%` | The sender sent exactly this part. The receiver wrote all of it except the last 32 bytes, which it holds back because they can be the digest |
| `eof-before-save` | The receiver has the whole stream. The file does not have its final name yet |
| `named-before-noted` | The file has its final name. The receiver has not noted that it saved it |
| `saved-before-complete` | The receiver noted the result. It has not sent `complete` |
| `50%-and-damaged` | As `50%` with both killed. One byte at 25% of the file is then changed on the receiver's disk |

A receiver that stays alive after `eof-before-save` finishes the save. One that dies at `named-before-noted` knows the name that it was about to give. When it starts again, it hashes the file with that name once, and notes the result. `disk_reread_bytes` does not count that read.

## What it measures

| Field | Meaning |
| --- | --- |
| `wire_retransmitted_bytes` | File bytes sent again, counted from what the receiver wrote. Exact. Without proofs |
| `disk_reread_bytes` | File bytes that the sender, and the receiver, read again from disk. Exact. The operating system can answer from its cache |
| `udp_sent_bytes` | Everything both peers sent, with QUIC overhead and lost packets. It changes a little from run to run |
| `wall_seconds`, `recovery_seconds` | From the first start, and from the cut, until the sender hears the result. One run each, so use them only for large differences |
| `peak_ram_bytes` | The most memory that one process of that side held |
| `files`, `duplicate_files` | Files in the receive folder at the end. One was sent |

The harness fails when a hash is wrong, or when an exact number differs from `expected()` in [`recovery.rs`](../../crates/peerdrop/benches/recovery.rs). **If you change what a recovery costs, change `expected()` in the same commit.**

## What it does not cover

- A power cut. Only the process dies, so bytes that were not synced to disk stay.
- A real network. Loopback has almost no delay and no loss.
- More than one file in a transfer.
