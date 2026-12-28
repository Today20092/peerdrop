# 10,000 small files (#35)

`crates/peerdrop/benches/many.rs` saves 10,000 files of 1 KiB two ways:

- `disk`: through `FolderDelivery` alone, 8 at a time, as over the data streams. No network, no delivery journal.
- `wire`: one v2 transfer of the same files between two nodes in one process, over loopback, from `send` to the last receipt.

`wire` minus `disk` is roughly what streams, messages and the journal cost beyond the disk.

```text
cargo bench -p peerdrop --bench many -- [--files 10000] [--size 1024] [--rounds 3]
```

`cargo test` runs it with 200 files to check that they arrive.

## 1,000 photo-sized files, 27 December 2026

`--files 1000 --size 3145728`: 1,000 files of 3 MiB, 3 GB in all. The Windows PC below (Ryzen 9 3950X), internal SSD, release build, loopback, both peers in one process. Other programs were running.

| Round | `disk` | `wire` | Rate of `wire` | Processor time, both peers |
| --- | ---: | ---: | ---: | ---: |
| 1 | 12.3 s | 46.2 s | 68 MB/s | 128 s |
| 2 | 7.8 s | 29.3 s | 107 MB/s | 116 s |
| 3 | 6.1 s | 29.3 s | 107 MB/s | 115 s |

- Here the disk is not the limit: it takes about a quarter of the time. The rate is that of [one large file](scheduling.md#a-small-file-beside-four-large-ones) on this PC.
- The process held 57 MiB at most.
- No energy meter was there. Reads from the disk were not counted.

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

On a real network ([27 December 2026](real-network.md#lan)), 10,000 files of 1 KiB took 4.9 s to Linux and 19.7 s to Windows: the disk decides there too.

## Open files on Linux, 18 December 2026

One Dell Inspiron 3847 (i5-4460, 8 GB, Patriot P210 SATA SSD, ext4), Ubuntu, release build, loopback, both peers in one process, on top of 452775e. Not a real network.

On the SSD with the usual limit of 1,024 open files, `wire` lost files: of 2,000, 198 ended `not_saved` and 33 `not_received`, each time. The cause was `Too many open files`. Small files end faster than the disk keeps them, and each one that waits for its syncs holds its file and its folder open. Nothing limited how many waited. A memory-backed `/tmp` hides it, as a sync costs nothing there.

Now at most 128 files of a process are between their first byte and their name (`IN_FLIGHT` in `folder.rs`; test `only_so_many_files_are_on_their_way_at_once`). A stream whose file waits is not read, which holds the sender back. No change on the wire.

| Run | Limit | Files | `disk` | `wire` | Saved |
| --- | ---: | ---: | ---: | ---: | --- |
| Before, SSD | 1,024 | 2,000 | – | 7.5 s | 1,769 of 2,000 |
| Before, SSD | 32,768 | 2,000 | 4.5 s | 0.61 s | all |
| After, SSD | 1,024 | 2,000 | 4.3 to 4.9 s | 0.72 to 0.87 s | all |
| After, SSD | 1,024 | 10,000 | 21.8 s | 3.9 s | all |
| Before, memory | 1,024 | 10,000 | 0.61 to 0.67 s | 2.6 to 2.7 s | all |
| After, memory | 1,024 | 10,000 | 0.62 to 0.65 s | 2.6 to 2.8 s | all |

- On a real disk `wire` is several times faster than `disk`: `disk` saves 8 at a time and each waits for its own syncs, while over the wire up to 128 wait together and share them. So `wire` minus `disk` says nothing there about what streams cost.
- The limit of 128 costs about a fifth against no limit (0.61 s to 0.72 to 0.87 s for 2,000 files). It was not tuned: one value, measured once.
- Run it on a disk with `TMPDIR=DIR target/release/.../many --bench --files 2000`: the temporary folder is where the files go.
