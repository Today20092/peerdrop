# Scheduling and rate limits

What [#36](https://github.com/Today20092/peerdrop/issues/36) changed in how a sender uses its streams, how it was measured, and what waits for real networks.

## What the sender decides

Every rule is fixed. It looks at the input once, before the first byte, so nothing can swing back and forth during a transfer. `--trace-out` writes the result as `planned`, and the library as `Event::Planned`: numbers and flags, no names.

| Decision | Input | Rule | Bound | Cost when it is wrong | Status |
| --- | --- | --- | --- | --- | --- |
| Streams at once | Round trip of the path in use, the receiver's `max_concurrent_streams` | 4 below 20 ms, else 8 | What the receiver allows | 8 on loopback took a sixth longer for 10 MiB files. 1 at 100 ms took 12.2 s in place of 3.4 s for 200 MiB ([source](long-distance.md)) | **Shipped** |
| Digest before the offer, so that one file uses all streams | Round trip, sizes, `bao_ranges` | At 20 ms or more, a file of 8 MiB or more, and fewer such files than streams | A quarter of the time that one stream needs. After 15 s `send` goes on [without the session](long-distance.md#files-that-take-longer-than-15-s-to-read), `fetch` and a spoken code stop | That wait | **Shipped** |
| Which file is next | Order of `accept`, size | In order. At most 4 MiB may take the last free stream | One stream makes no exception | A small file behind four large ones: 2347 ms in place of 172 ms (below) | **Shipped** |
| Bytes on their way | The windows | 2 MiB for each stream and 16 MiB for each transfer, to send and to receive | The windows are the limit, whatever the disk does | A small window halves the rate at 100 ms ([source](windows.md)) | **Shipped**, fixed |
| Files that wait for the disk | Files between their first byte and their name | At most 128 in a process. A stream whose file waits is not read | 128 | A fifth more time than no limit, which lost files ([source](many.md#open-files-on-linux-18-december-2026)) | **Shipped** |
| Small files in one stream | Size, `x-small-batch` | At most 256 KiB each, 256 files or 4 MiB for each batch | Off unless both peers list it | Not measured on a network. At most the quarter that is not disk ([source](many.md)) | **Deferred** to #34, off |
| Compression | Name, and a sample of 256 KiB | Pack when the sample shrinks by an eighth | 8 MiB window. Off unless both list it | Text on a fast link: up to a quarter slower. On a slow one 3.3 times faster ([source](compression.md)) | **Deferred** to #34, off |
| Reuse of an earlier copy | A note for the same peer and path, `blake3` | Ask only for groups that differ | 7 looks, off unless asked | One byte inserted at the start: 511 ms in place of 375 ms, no bytes saved ([source](content-reuse.md#one-byte-changes-on-loopback)) | **Deferred** to #34, off |
| Keeping a connection | The app, `multi_transfer` | The app asks for it with `Node::keep_warm`. The node ends it after 60 idle seconds or [when it no longer fits](../../crates/peerdrop/README.md#send-several-jobs-to-the-same-peer) | One for each peer, of one node, so one key and one route policy | A new one costs 18 to 24 ms on loopback ([source](ttfb.md#reusing-an-outbound-connection-26-december-2026)) | **Shipped** for apps. The command ends after one transfer, so it keeps none |
| A different number of streams during a transfer | – | None | – | – | **Deferred** to #34 (below) |
| Battery, heat, a metered link | – | None. The app or the person sets `max_rate`, or pauses | – | Not measured, no energy meter | **Deferred** to #180 |

The fixed policy is also the fallback. An extension that is off, or that one peer does not list, changes nothing: the send test in [`v2_small_batch.rs`](../../crates/peerdrop/tests/v2_small_batch.rs) checks the plan with the extension at both ends and at one.

High latency and loss: [streams and loss](long-distance.md) and [windows](windows.md), on a simulated Linux link. Damaged partial files: [recovery](recovery.md). Changed input: [reuse](content-reuse.md). Thousands of files: [many](many.md).

## Order of accept

The sender starts files in the order the receiver lists them in `accept` ([§6.4](../protocol/peerdrop-v2.md#64-accept-and-decline)). The scenario `the_sender_keeps_the_order_of_accept` checks it with one stream at a time, for every peer the kit runs. The Rust and Python peers pass.

## A small file beside four large ones

**Before:** a transfer has 4 streams (since then [8 to a far peer](long-distance.md)). Four large files ahead of a small one held all of them, and the small one waited until a large one ended.

**Now:** when large files would take the last free stream, a file or a range of at most 4 MiB takes it first ([§7](../protocol/peerdrop-v2.md#7-data-streams) allows this). Otherwise the order of `accept` holds. With one stream there is no exception. Nothing changes on the wire.

The test `v2_schedule::a_small_file_does_not_wait_behind_four_large_ones` holds the large files' bytes back until the small file is saved. It fails without the change.

`cargo bench -p peerdrop --bench ttfb -- --mixed --trials 5`: four files of 64 MiB, then one of 1 MiB, in one transfer over a kept connection. Loopback, both peers in one process, optimised build, Windows 11, one PC:

| | Small file saved, median (5 trials) | All saved, median |
| --- | --- | --- |
| Before (`v2/next`) | 2347 ms (1971 to 3231) | 2499 ms |
| After | 172 ms (139 to 457) | 2177 ms |

The small file arrives about 14 times sooner. The whole transfer takes as long as before.

`python scripts/perf.py --base v2/next`: **quiet**. Small-file p95 startup 40.5 ms against 40.5 and 70.7 ms for the base runs; bulk 112.4 MB/s against 112.0 and 104.8 MB/s.

## What the tests pin

Each test in [`v2_schedule.rs`](../../crates/peerdrop/tests/v2_schedule.rs) uses generated data and counters. None compares a speed.

| Test | What it shows |
| --- | --- |
| `one_stream_takes_the_files_in_the_order_of_accept` | A receiver that allows one stream gets a 6 MiB file, then 5000 bytes, then 10 bytes, as it asked. One source is open at a time |
| `large_files_move_on_while_small_ones_keep_arriving` | After each of eight small files, sent as transfers of their own, all four large ones go on by 512 KiB |
| `a_slow_destination_bounds_the_open_files_and_the_bytes_on_their_way` | A store that takes nothing leaves four of seven sources open, and at most 16 MiB on its way |
| `a_cancelled_transfer_gives_its_place_back_and_the_rate_still_holds` | Twice as many transfers are cancelled as a session may have at once. The next one runs, and keeps to its rate |

Not measured in these tests: a long round trip, loss, a slow real disk, processor time and energy. [#180](https://github.com/Today20092/peerdrop/issues/180) has to bring those before the scheduler changes.

## A capped rate

`peerdrop send --max-rate 2M` and `retry --max-rate`, and `SendOptions::max_rate` in the library, cap the bytes per second of one transfer, over all its streams together. Version 1 transfers keep it too.

- **How:** each piece of a file waits its turn before it is written, so the average never goes over the rate. QUIC's flow control is not involved: what is written is sent at once, and the windows never fill.
- **No spurious timeouts:** a piece is at most a quarter of a second of the rate. A receiver gives up after 60 s without a byte; at a slow rate a whole chunk of 256 KiB would take longer than that, a piece never does.

The test `v2_schedule::a_capped_rate_holds_over_every_stream_and_times_nothing_out` sends two files of 128 KiB at 32 KiB/s while the receiver gives up after 2 s of silence. Each file would be one 4 s write without pieces. It needs at least 7.75 s and 80 % of the rate on average, and every file saved. Without the pieces it fails at once.

`python scripts/max_rate.py PEERDROP_BINARY --rate 1M --seconds 60` sends one file between two homes on this PC through the command (`serve --local`, a token, `send --max-rate`). Debug build: **62,914,560 bytes in 60.0 s, 100.0 % of 1 MiB/s, arrived**. For the ticket's run of several minutes, give `--seconds 300`; that was not run.

## Adaptive concurrency: deferred until #34

Adaptive concurrency changes how many streams a transfer opens from what the link does: more streams on a fast link with a long round trip, fewer on a lossy or memory-starved one. Loopback cannot show any of that. It has no round trip to speak of and no loss, so the 2 MiB `send_window` never limits it:

- one file of 32 MiB on one stream: 112 MB/s (perf bulk median, above);
- four files of 64 MiB beside one of 1 MiB: 257 MiB in about 2.2 s, about 120 MB/s (the mixed bench, after).

Four streams move about as much as one. The limit on this PC is the processor and the disk, not the windows, so a controller tuned here would learn nothing. **Defer** it until [#34](https://github.com/Today20092/peerdrop/issues/34) measures LAN, WAN, lossy and relayed links on real hardware, and separates `send_window`, the per-stream receive window and the number of streams. Then compare fixed 4 streams against an adaptive count on those links, with the memory budgets of #34 as the bound.
