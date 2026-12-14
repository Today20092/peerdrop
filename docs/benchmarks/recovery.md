# Recovery benchmark

This benchmark measures what an interrupted transfer costs. A sender and a receiver run as two processes on one computer. At an exact byte, the harness kills one of them or both, and starts what it killed again. The transfer then continues until the sender hears that the file arrived.

[`recovery-control.json`](recovery-control.json) holds the results from before recovery existed in v2. Issues #21, #22 and #27 compare with it. It has two baselines, made with the same input:

| Baseline | What it is |
| --- | --- |
| `v1-prefix-resume` | v1 keeps the first part of a file, checks it, and sends the rest |
| `v2-restart-from-zero` | The v2 baseline of #8 sends the whole file again |

## Run it

```sh
cargo bench -p peerdrop --bench recovery                                                          # show the table
cargo bench -p peerdrop --bench recovery -- --out ../../docs/benchmarks/recovery-control.json     # also write the file
```

It takes about 12 minutes, because a peer that stays alive needs up to 30 seconds to notice that the other one died. `--out` starts from `crates/peerdrop`. To compare a change, write to another file: the control file stays as it is.

`cargo test` runs a short version, with a smaller file and only "both killed". It checks every byte count, hash and file count.

## Results

100 MiB file, both peers killed, Windows, optimised build:

| Cut | v1 sent again | v1 read again (sender + receiver) | v2 sent again | v2 read again (sender only) |
| --- | --- | --- | --- | --- |
| `1%` | 32 B | 1 + 1 MiB | 1 MiB | 1 MiB |
| `50%` | 32 B | 50 + 50 MiB | 50 MiB | 50 MiB |
| `99%` | 32 B | 99 + 99 MiB | 99 MiB | 99 MiB |
| `eof-before-save` | 0 | 100 + 100 MiB | 100 MiB | 100 MiB |
| `saved-before-complete` | 0 | 0 | 100 MiB | 100 MiB |

Each process held about 25 MiB of memory at most.

## Where it cuts

| `cut` | State at the cut |
| --- | --- |
| `1%`, `50%`, `99%` | The sender sent exactly this part. The receiver wrote all of it except the last 32 bytes, which it holds back because they can be the digest |
| `eof-before-save` | The receiver has the whole stream. The file does not have its final name yet |
| `saved-before-complete` | The file has its final name. The receiver has not sent `complete` |

A receiver that stays alive after `eof-before-save` finishes the save.

## What it measures

| Field | Meaning |
| --- | --- |
| `wire_retransmitted_bytes` | File bytes sent again. Exact |
| `disk_reread_bytes` | File bytes that the sender, and the receiver, read again from disk. Exact. The operating system can answer from its cache |
| `udp_sent_bytes` | Everything both peers sent, with QUIC overhead and lost packets. It changes a little from run to run |
| `wall_seconds`, `recovery_seconds` | From the first start, and from the cut, until the sender hears the result. One run each, so use them only for large differences |
| `peak_ram_bytes` | The most memory that one process of that side held |
| `files`, `duplicate_files` | Files in the receive folder at the end. One was sent |

The harness fails when a hash is wrong, or when an exact number differs from `expected()` in [`recovery.rs`](../../crates/peerdrop/benches/recovery.rs). **If you give v2 recovery, change the v2 half of `expected()` in the same commit.**

## Known gap: v2 saves a second copy

The v2 baseline does not remember deliveries. If the file was saved and the sender did not hear it, a retry saves it again as `input (2).bin`. This occurs in 4 of the 15 interrupted v2 cases: every `saved-before-complete` case, and `eof-before-save` when only the sender dies. The harness expects exactly one duplicate there, and none in all other cases. Issue #24 closes this gap.

## What it does not cover

- A power cut. Only the process dies, so bytes that were not synced to disk stay.
- A real network. Loopback has almost no delay and no loss.
- More than one file in a transfer.
