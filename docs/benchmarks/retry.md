# Retry preparation benchmark

This benchmark measures what a sender does before it tries a delivery again: it makes digests (outboards) so that the receiver can ask for missing or damaged ranges. It covers tickets 3 and 4 of the [2026-12-15 audit](../audits/2026-12-15-peerdrop.md).

## Retry after a delivery check

On 18 December 2026 we interrupted a 256 MiB send at 99% on Windows
loopback. The receiver confirmed 252 of the 256 one-MiB files. Both
strategies reconnected, asked for status and had two seconds to prepare
digests in a fresh cache. The newer strategy prepares unfinished files
first. For a confirmed file it reads the current bytes for the root hash
and defers the index of range proofs until requested.

```sh
cargo bench --locked -p peerdrop --bench retry -- --after-check --mib 256 --rounds 3
```

| Strategy | Range indexes | Preparation | Through receipt | UDP bytes, both peers |
| --- | ---: | ---: | ---: | ---: |
| Build an index for each file | 256 | 523 ms | 565 ms | 2,913,495 |
| Prioritize unfinished files | 4 | 159 ms | 200 ms | 2,913,368 |

These are medians of three optimized runs per strategy in alternating
order. Both timers include connection and status. Total times ranged
from 403 to 580 ms and 169 to 207 ms respectively. Both strategies read
all 256 MiB for digests. The saving here comes from local preparation.
The benchmark checks every file and rejects duplicate copies. It compares
two strategies in one binary with the files in the system cache.

## Earlier cache and retry measurements

The historical warm runs below trusted a cached root on a metadata match.
Current builds verify the source bytes even on a cache hit, because the
receiver can reuse groups it never requests. A warm index still saves
rebuilding and writing the tree. `prep_read_bytes` counts the sizes of
completed digests in both modes. It excludes interrupted reads and any
extra pass required to rebuild a stale tree.

```sh
cargo bench -p peerdrop --bench retry -- [--photos 10000] [--mib 1024] [--budget-ms 2000]
```

It takes about 8 minutes and needs about 3 GiB of free disk. `cargo test` does not run it.

- **`cache`** digests `--photos` files of 64 KiB each. `cold` starts with an empty cache. `warm` uses a new handle when every outboard is already there.
- **`retry`** sends `1x` (one file of `--mib` MiB) or `many` (`--mib` files of 1 MiB). It stops the sources at 1%, 50% or 99% of all bytes, pauses, and then sends again with the same delivery id. Before the retry, the sender does one of four things:
  - `prefix`: makes no digest, so each file continues from the end of its part
  - `cold`: makes every digest with an empty cache. This is what `peerdrop retry` did before ticket 4.
  - `warm`: makes every digest, with every outboard already there
  - `budget` makes digests for at most `--budget-ms`. What is left goes as `prefix`. The CLI retains this two-second budget after the delivery check.

The harness fails if a received file differs from its source, or if the inbox holds a second copy.

### Results

Windows, optimized build, loopback, one run each. The files were in the system's file cache, so these numbers do not include the time to read a disk. On a hard disk or a slow card, a cold digest costs far more.

### Cache: 10,000 files of 64 KiB

| Case | Before ticket 3 | After |
| --- | --- | --- |
| `cold` | 95.5 s | 15.65 s |
| `warm` | 4.6 s | 2.87 s |

Previously each new outboard listed and sorted every entry in the folder. A handle now counts once and checks the writer identity under a file lock on each miss. It recounts when another writer took over or it needs to evict entries. It sorts only for eviction. The 32-byte `.writer` file is separate from the outboard budget. The test `a_cache_with_room_is_counted_once` checks that 2,000 new files cause one count. Warm hits bypass the lock file. One run cannot establish a warm speedup.

### Retry: 1 GiB

These 1 GiB measurements precede the cross-process lock. The final build repeated the 10,000-file cache measurement above and used 4 MiB for the retry correctness run.

`first` is the time from the start of the retry, digests included, to the first progress. `read` is what the digests read (`prep_read_bytes`). `wire` is the bytes that both peers sent over UDP.

| Shape | Cut | `prefix` first / total | `cold` first / total, read | `warm` first / total | `budget` first / total, read |
| --- | --- | --- | --- | --- | --- |
| `1x` | 1% | 0.09 / 12.6 s | 1.1 / 11.6 s, 1 GiB | 0.09 / 17.4 s | 1.1 / 11.3 s, 1 GiB |
| `1x` | 50% | 0.88 / 6.0 s | 4.6 / 14.1 s, 1 GiB | 0.13 / 8.9 s | 1.1 / 7.6 s, 1 GiB |
| `1x` | 99% | 1.6 / 2.3 s | 1.0 / 3.5 s, 1 GiB | 0.08 / 2.3 s | 1.2 / 3.5 s, 1 GiB |
| `many` | 1% | 0.97 / 13.0 s | 5.4 / 17.8 s, 1 GiB | 3.1 / 15.2 s | 4.2 / 15.1 s, 0.66 GiB |
| `many` | 50% | 0.31 / 7.1 s | 4.6 / 10.1 s, 1 GiB | 2.9 / 9.5 s | 3.1 / 8.7 s, 0.64 GiB |
| `many` | 99% | 0.15 / 1.1 s | 3.1 / 3.9 s, 1 GiB | 0.50 / 0.61 s | 2.1 / 2.5 s, 0.82 GiB |

At each cut, all four cases sent about the same number of bytes: 1.09 GB at 1%, 0.55 GB at 50% and 11 MB at 99%.

- **A plain cut gains nothing from a cold digest.** The bytes on the wire are the same. The digest adds a whole extra read before the first progress, even for the 990 files that were already saved at 99%.
- **The budget bounds that cost.** With `many`, the retry starts after 2 seconds, not after the whole folder has been read. With `1x`, one cold digest took about 1 second here, which fits within the budget.
- **Digests still matter for damage.** In the [recovery benchmark](recovery.md), a damaged part costs 32 KiB with ranges and 50 MiB without them. So the retry keeps digests and bounds them, rather than dropping them.
- **For `budget`, `read` counts only the digests that finished.** A digest that the budget cut off stops at its next 256 KiB and is not counted.

## What it does not cover

- Cold disk reads. Every file was in the file cache.
- More than one run per case in the earlier measurements. Use those times only to spot large differences.
- Damaged parts. The [recovery benchmark](recovery.md) covers them.
- A real network.
