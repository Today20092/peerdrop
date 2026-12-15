# 10,000 small files (#35)

`crates/peerdrop/benches/many.rs` saves 10,000 files of 1 KiB two ways:

- `disk`: through `FolderDelivery` alone, 8 at a time, as over the data streams. No network, no delivery journal.
- `wire`: one v2 transfer of the same files between two nodes in one process, over loopback, from `send` to the last receipt.

`wire` minus `disk` is roughly what streams, messages and the journal cost beyond the disk.

```text
cargo bench -p peerdrop --bench many -- [--files 10000] [--rounds 3]
```

`cargo test` runs it with 200 files to check that they arrive.

## What step 1 changed

Before: each file synced its data, took its name, then synced its folder (Unix) or itself again (Windows).
Now: each file syncs its data and takes its name; then the first file to wait syncs the names of every file named so far, and only then does any of them answer `saved`.
Unix syncs each folder on the way, so new folders last too. Windows syncs the last renamed file: its log flush covers the earlier renames, because renames happen in ticket order.
A failed data sync or rename fails only that file (`folder.rs` tests `saved_comes_after_the_name_is_on_disk_and_names_sync_together` and `a_failure_in_a_batch_fails_only_its_own_file`).
Python syncs each folder on the way after the move, on POSIX, file by file.

## Results

One Windows 11 PC, internal SSD (C:), release build, loopback only. This is not a real network: #34 is still to come.
Old and new binaries alternated, one round each:

| Pair | before disk | before wire | after disk | after wire |
| --- | ---: | ---: | ---: | ---: |
| 1 | 19.5 s | 30.7 s | 20.3 s | 24.1 s |
| 2 | 18.4 s | 29.6 s | 18.6 s | 25.8 s |
| 3 | 19.6 s | 31.0 s | 19.4 s | 25.7 s |

- The transfer of 10,000 files went from about 30 s to about 25 s, in every pair.
- `disk` alone did not change measurably; why the transfer gains and `disk` does not is not known.
- What remains beyond the disk is about 6 s, 0.6 ms per file, about a quarter of the time. Most of the rest is making files on Windows (an earlier run without any sync still took 11 to 21 s for the files alone, likely the virus scanner).
- Runs on this PC vary a lot: an earlier unalternated run gave `disk` from 20 to 53 s.

## Decision

Ship step 1. Defer step 2 (`x-small-batch` wire framing) until #34 measures 10,000 files on real hardware and networks: on loopback, the disk takes three quarters of the time, so batching streams could save at most the last quarter.
