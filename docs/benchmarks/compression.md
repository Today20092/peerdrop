# Bounded compression (#37)

`x-compress-zstd` ([§11.6](../protocol/peerdrop-v2.md#116-compression-x-compress-zstd)) packs each file in its own Zstandard frame. It is an experiment and is off by default: `NodeOptions::compress` in Rust and `Peer.compress` in Python. This page has the measurements and the decision.

## What was built

- **One file, one frame.** A packed stream is a mode 0 stream with `flags` `1`. `body_len` is the exact number of file bytes, and the BLAKE3 digest is of the file's own bytes. Packing never spans two files, and ranges are never packed.
- **The sender decides.** It packs at level 3 and only when both peers list the capability. It sends a file as it is when the file has a known packed type (`.zip`, `.jpg`, `.mp4`, `.zst` and others), or when its first 256 KiB do not shrink by an eighth at level 1.
- **The receiver is bounded.** It refuses a body that does not start with the magic of a Zstandard frame, before its decoder sees a byte, so a legacy frame never skips the window limit. It refuses a window over 8 MiB or a dictionary. It unpacks 128 KiB at most per step and counts each piece before it writes it. The first byte over `body_len` stops the stream and the result is `not_received`. It keeps nothing of a packed stream that did not end whole, so a few bytes cannot leave a large part on disk.
- **Both peers.** Rust uses the `zstd` crate without its legacy formats, and not in the browser build. Python uses `compression.zstd`, which came with Python 3.14. An older Python does not list the capability, because the experiment does not justify a new dependency.

## Security tests

[`compress-v2.json`](../protocol/fixtures/compress-v2.json) has packed streams and the results that a receiver must give. Its frames are written by hand from RFC 8878 with raw and RLE blocks, so no zstd version can change them. The Rust receiver gets each stream over loopback (`crates/peerdrop/tests/v2_compress.rs`). The Python one reads it through its body reader, and a test sends packed streams through its real receiver (`interop/python/tests/test_v2_compress.py`). Both give every result in the file:

| Case | Result |
| --- | --- |
| A zip bomb: 256 MiB from 8 KiB, offered as 205 bytes | `not_received` |
| One byte more, or one byte less, than offered | `not_received` |
| A frame that claims 1 TiB, a window of 16 MiB, a dictionary | `not_received`, before anything is reserved |
| A frame of zstd 0.7, a skippable frame alone or before the frame | `not_received`, before the decoder sees a byte |
| A second frame, a reserved block type, no frame, a frame cut short, a byte after the digest | `not_received` |
| A changed byte, or the digest of the packed bytes in place of the file's | `hash_mismatch` |
| A window of exactly 8 MiB, no size in the frame, an empty file, the rest of a file | `saved`; the rest of a file over loopback too |
| Flag 1 with an unknown length or in mode 1, flags 2 and 3, flag 1 without both peers listing it | Protocol error, code 1 |

A test in each implementation builds a 4 GiB bomb (128 KiB on the wire) offered as 5 bytes:

- **Rust:** `not_received` in well under 5 s. During the whole receipt the process held less than 32 MiB more on the Rust heap.
- **Python:** the peak in `tracemalloc` stays below the stream plus 512 KiB.

zstd's own C memory is not in these counts. It is bounded by the 8 MiB window cap.

## How it was measured

`crates/peerdrop/benches/compress.rs` sends one file between two nodes in one process, over loopback, from disk to disk. It runs compression off and then on, in turn, for:

- `log.txt`: generated log lines that pack to 28%, as text and logs do;
- `noise.bin`: random bytes, which stand in for photos, video and archives.

The bench records the time and the bytes that the sender's socket sent. It also records the CPU time and the growth of the working set of both peers together, since they share the process. `--rate` paces the sender with `max_rate`. This limits the bytes on the wire, as a slow link does, but has none of a real link's delay or loss. This repository has no other way to simulate a slow link, and nothing changed this PC's network settings.

```text
cargo bench -p peerdrop --bench compress -- --mib 256 --rounds 3
cargo bench -p peerdrop --bench compress -- --mib 64 --rounds 3 --rate 12
```

## Results

One Windows 11 PC, release build, loopback only, 2026-12-15, with the PC idle. The build ran at below-normal priority on 16 of 32 threads, as all builds on this PC do. **These are not network results: LAN, slow WAN and relay need the hardware of #34.**

Unpaced loopback, 256 MiB, three rounds:

| File | Compression | MB/s | Wire bytes | CPU, both peers | Working set growth |
| --- | --- | ---: | ---: | ---: | ---: |
| `log.txt` | off | 110, 83, 110 | 274.6 M | 7.1 to 7.6 s | 4 to 6 MiB |
| `log.txt` | on | 85, 101, 89 | 77.6 M (28%) | 5.2 to 5.7 s | 7 to 8 MiB |
| `noise.bin` | off | 94, 115, 103 | 274.6 M | 6.8 to 7.7 s | 3 MiB |
| `noise.bin` | on | 109, 98, 107 | 274.6 M (100%) | 6.9 to 7.8 s | 3 to 4 MiB |

Sender paced to 12 MB/s, 64 MiB, three rounds:

| File | Compression | MB/s of file | Wire bytes |
| --- | --- | ---: | ---: |
| `log.txt` | off | 12, 12, 12 | 68.7 M |
| `log.txt` | on | 40, 39, 35 | 19.4 M (28%) |
| `noise.bin` | off | 12, 12, 12 | 68.7 M |
| `noise.bin` | on | 12, 12, 12 | 68.7 M |

An earlier run while the Python tests used the PC gave the same picture. Packed text went at 78 to 91 MB/s, against 103 to 112 MB/s without packing. In the paced runs, the CPU figures varied from 1 to 4 s whether compression was on or off, so they say nothing.

- **Wire bytes:** text goes at 28% of its size. Noise and known packed types go at their full size, and the sample check adds nothing measurable.
- **A slow link:** where the link is the limit, packed text arrives 3.3 times sooner.
- **A fast link:** unpaced loopback runs near 110 MB/s. There, packed text was slower in two of three rounds, by up to a quarter. One stream packs and unpacks inline, one file at a time, so zstd becomes the limit. The run where the plain transfer dropped to 83 MB/s shows how much this PC varies.
- **CPU:** less CPU in all with text (about 5.5 s against 7.3 s), because QUIC encrypts fewer bytes. Noise costs the same.
- **Memory:** a few MiB more while packing, far below the 8 MiB window cap per stream.

## Decision

**Keep the default off.** The [CLI experiment](../commands.md#send-fewer-bytes) and the [Windows to Linux trial](transfer-performance.md) now cover a live Rust to Python transfer. The mixed results still argue for measuring each workload before enabling compression.

The output and window limit tests passed here. In these loopback tests, noise cost about the same either way. Packing paid on a slow link and cost up to a quarter of the speed on a fast one. The [LAN trial](transfer-performance.md) also found a slower result on random data. For each link, #34 should measure the same two files with compression off and on, using this bench or the command, from two separate devices.

1. **Gigabit LAN and Wi-Fi:** throughput, and CPU on each device apart. This shows whether packing slows a fast link down, and on which side.
2. **Slow WAN** with real delay and loss, for example 10 to 50 Mbit/s and 50 to 150 ms: throughput and wire bytes.
3. **Relay:** throughput and the bytes that pass through the relay.
4. **A weak device**, such as a phone or a small ARM board, as sender and as receiver: CPU and throughput.

Ship if packing never costs more than a few percent on the LAN and Wi-Fi runs and still wins on WAN and relay. Otherwise, first make the sender adaptive: it would pack only while the link, not the CPU, limits the rate. Then measure again.

See [the remaining promotion criteria](../extensions.md).
