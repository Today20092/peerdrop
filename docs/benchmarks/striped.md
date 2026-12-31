# One large file in stripes: `x-striped`

Measured on 31 December 2026, for [#291](https://github.com/Today20092/peerdrop/issues/291). Base revision `779af8eb`, striped `15628f1e`.

[`x-striped`](../protocol/extensions/x-striped.md) sends one large file over up to 8 streams without reading it first. Today a sender [reads the file for its digest](long-distance.md) and then sends ranges ("read-first").

## Decision

**Don't replace read-first. `x-striped` stays a draft experiment, off by default.**

- **Its large gain has a much smaller fix.** Above about 15 s of reading, `main` falls back to one stream. Striped was then about 3 times as fast. Letting the sender finish its read ("read on", a separate change of about 140 lines with its tests, and nothing new on the wire) gave 94% of that gain at 20 GiB and 97% at 6 GiB.
- **It loses everything when the receiver is killed.** Read-first kept half of the file, striped nothing ([below](#a-receiver-killed-halfway)). It is not ready to leave `x-` while that holds, whatever its speed.
- **It is a lot of code** for what is left: about 2,650 lines, 1,970 of them in one module, and 1,480 lines of tests.

What is left is the time of the first read: the first byte after 0.3 s, where read-first needs 4 s for 1 GiB and 83 s for 20 GiB from this SSD. That is worth another look for a file that nobody can read ahead, or for a disk much slower than the network.

## Files on a real disk

A Dell desktop from 2013 was both peers: Core i5-4460 (4 cores), 8 GB of memory, SATA SSD (Patriot P210), Linux in Docker, `tc netem` on loopback with a round trip of 100 ms. The file cache was emptied before each run. The three sides alternated in one session. Times are from process start to exit, with the receipt.

| File | Runs of each | `main` | Read on | Striped |
| --- | ---: | ---: | ---: | ---: |
| 1 GiB | 3 | 13.6, 14.1, 19.0 s | 13.8, 14.2, 14.2 s | 10.2, 10.2, 16.2 s |
| 6 GiB | 2 | 393.6, 397.2 s | 139.4, 142.4 s | 127.1, 136.6 s |
| 20 GiB, larger than the memory | 1 | 1,268.3 s | 489.9 s | 444.1 s |

| Median first byte | `main` | Read on | Striped |
| --- | ---: | ---: | ---: |
| 1 GiB | 4.3 s | 4.3 s | 0.3 s |
| 6 GiB | 15.3 s | 22.9 s | 0.3 s |
| 20 GiB | 15.3 s | 83.4 s | 0.3 s |

At 20 GiB the sender held 29, 80 and 68 MiB of memory, the receiver 33, 83 and 67 MiB.

## Files on a memory disk

Linux in WSL 2 with 8 threads of a Ryzen 9 3950X, `tc netem` on loopback. Here the first read costs almost nothing. Median, with the fastest and slowest run.

| Round trip, loss | Input | Runs of each | `main` | Striped | First byte |
| --- | --- | ---: | ---: | ---: | ---: |
| 100 ms | 200 MiB | 5 | 3.58 s (3.38–3.87) | 3.58 s (3.31–3.67) | 0.40, 0.31 s |
| 100 ms | 400 MiB | 5 | 5.68 s (5.55–5.81) | 5.26 s (4.95–5.60) | 0.48, 0.31 s |
| 200 ms | 200 MiB | 5 | 6.34 s (5.82–6.50) | 6.56 s (6.28–6.62) | 0.70, 0.61 s |
| 100 ms, 1% each way | 200 MiB | 5 | 4.45 s (4.27–4.66) | 4.57 s (4.40–5.30) | 0.40, 0.31 s |
| 50 ms | 200 MiB | 5 | 2.62 s (2.49–2.73) | 2.55 s (2.17–2.57) | 0.25, 0.16 s |
| 24 ms | 200 MiB | 5 | 1.99 s (1.94–2.08) | 1.98 s (1.80–2.18) | 0.17, 0.09 s |
| 100 ms, 100 Mbit/s | 60 MiB | 5 | 7.65 s (7.64–7.73) | 7.65 s (7.50–7.74) | 0.34, 0.31 s |
| 100 ms | 24 files of 10 MiB | 5 | 3.78 s (3.44–4.01) | 3.79 s (3.59–4.11) | 0.31, 0.31 s |
| 100 ms, `fetch` | 200 MiB | 5 | 3.83 s (3.63–3.90) | 3.76 s (3.70–3.90) | 0.81, 0.42 s |
| 0 ms | 200 MiB | 10 | 1.40 s (1.32–2.73) | 1.36 s (1.22–1.70) | 0.01, 0.01 s |
| 0 ms | 24 files of 10 MiB | 7 | 1.71 s (1.62–1.88) | 1.65 s (1.58–1.90) | 0.01, 0.01 s |

Only 400 MiB at 100 ms shows a difference larger than the spread of most runs, about 7%. At 100 Mbit/s the striped receiver used 6.8 s of processor time where `main` used 2.2 s. The cause is not known.

**What it costs when it is off.** Nothing that these runs show:

| Row | `main` | Striped build, flag off | Flag on at one side only |
| --- | ---: | ---: | ---: |
| 100 ms, 200 MiB, 6 runs | 3.58 s (3.29–3.78) | 3.44 s (3.39–3.86) | 3.61 s (3.40–3.80) |
| 0 ms, 200 MiB, 10 runs | 1.40 s (1.32–2.73) | 1.44 s (1.32–2.52) | |
| 0 ms, 24 files of 10 MiB, 7 runs | 1.71 s (1.62–1.88) | 1.59 s (1.49–1.85) | |

[`perf.py`](perf.md) with the flag off gave no verdict twice, because the PC was too busy, and "quiet" the third time.

## A receiver killed halfway

400 MiB at 100 ms, held to 40 MB/s, the receiver's process killed after 6 s and started again, then `retry`. Two runs of each, with earlier builds (`05b2e734` and `08b13dae`).

| | Read-first | Striped |
| --- | ---: | ---: |
| Bytes kept | 210,026,496 and 212,811,776 | 0 and 0 |
| Packets that the retry sent | about 148,000 | about 296,000, the whole file |

Both arrived with the right SHA-256 in the end. Striped writes its stripes out of order into a file with holes, and keeps no record on the disk of which ones it has. After a pause it keeps only the part without holes at the start.

## What a stranger can newly make a receiver do

Only a receiver that turned `x-striped` on, and accepted the offer. This comes from reading the code; [the tests](../../crates/peerdrop/tests/v2_striped.rs) send the bad input.

- **Write bytes that no digest of the file covers yet.** Each stripe has its own digest, but the sender names it. The digest of the whole file is checked at the end, and a mismatch deletes the partial file. Read-first checks each piece against the digest in the offer.
- **Keep some memory:** 32 bytes for each MiB that arrived, not for each MiB offered. At most 65,536 stripes.
- **Send again:** at most 2 retries for a stripe and 256 for a file.
- Stripes that overlap, leave the file or are not aligned are refused before anything is written.

## How it was measured

Every run saved a file with the right SHA-256. The load was recorded before each run: 0.4 to 3.0 on the Dell, 2.2 to 5.5 in WSL, with other work running on that PC. The rule for leaving out a round was written before any time was read, and used only signals from outside: a load above 5 on the Dell or 6 in WSL, or more than 85% of the PC's processor in use. It removed no round here. An earlier Dell session was stopped and repeated as a whole to add the third side. The rule had removed one of its rounds.

**Not measured:** a real long-distance link, a relay, a phone, a hard disk, and Windows or macOS over a long way. One round at 20 GiB shows the size of the gap to `main`, and not whether striped or reading on is faster by a few per cent.

**Not built:** the schema and the shared test vectors, and a second implementation. [A promotion](../extensions.md#promote-it) needs them.
