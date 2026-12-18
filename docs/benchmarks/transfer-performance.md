# What saves bytes and time

Measured on 18 December 2026. The base revision is `452775e`. The numbers
below separate changes to the implementation from comparisons between two
options in the same build. Only the LAN measurements used two computers.

## Choose a transfer mode

| Workload | Start here |
| --- | --- |
| A folder of files for one peer | Use one `send`. For separate jobs, keep an authenticated session open if both peers negotiated `multi_transfer`. |
| Only some files from an incoming offer | [Inspect the pending offer](../commands.md#accept-only-the-files-you-need) and approve the exact paths. Unselected files send no payload. |
| Repeated records over a limited uplink | Try [per-file compression](compression.md) at both ends. Measure with representative input. |
| Photos, encrypted archives or unknown content on a fast LAN | Start with the default. The sender skips common packed extensions, but sampling other files still costs work. |
| A new version from the same authenticated sender | Consider [verified reuse](content-reuse.md). Use a new delivery ID for changed content. |
| A process died after sending | Keep the original ID. Ask `check` first. Only retry when the result calls for it. |

See [CLI flags and caveats](../commands.md#send-fewer-bytes) and the
[application guide](../bindings.md). The measurements keep authentication,
content verification and the saved receipt in the transfer path.

## Direct LAN

The sending computer ran optimized Rust on Windows 11 over Wi-Fi. The
receiver ran the independent peer from `452775e` on Python 3.14.4 and Linux,
using wired Ethernet. A private control channel exchanged ephemeral **public** endpoint
IDs and a port. The receiver accepted only those senders and the expected
names and sizes in a temporary inbox. Each peer checked content during the
transfer. The receiver also independently reconstructed and compared every
file byte for byte.

Each option used six fresh connections. On each connection, five 1 KiB
jobs preceded three 16 MiB files. The sender alternated which option went
first and tried all six orders of the large files. Each timed interval runs
from `send` on an open connection through the `saved` receipt. File creation
and setup are outside it. Bytes count the sender's IPv4 and IPv6 UDP
payload counters during that interval, including QUIC overhead. They omit
the reverse direction, link headers and setup. Medians use six samples per
large file and option. These are comparisons of **compression off and on**
in one build.

| 16 MiB input, no rate limit | Off | On | Sender UDP bytes off | Sender UDP bytes on |
| --- | ---: | ---: | ---: | ---: |
| Identical JSON lines | 229.0 ms | 54.6 ms | 17,168,672 | 4,059 |
| JSON with varying counts and sequence numbers | 227.8 ms | 80.4 ms | 17,168,586 | 541,303 |
| Pseudorandom bytes | 204.8 ms | 295.3 ms | 17,169,032 | 17,166,277 |

The repeated log arrived 4.2 times faster and used about 1/4,230 of
the sender bytes. The varying records arrived 2.8 times faster and used
about 1/32 of the bytes. Random data was slower with compression enabled.
Sampling, file order, network conditions and the amount of data already
sent on each connection can all affect timing. These runs do not isolate
one cause of that slowdown.

With compression off, median connection setup was 24.6 ms and 9,956
sender UDP bytes. The first 1 KiB job took 24.3 ms. The next four took
26.3 ms each at the median across 24 jobs. Keeping a connection avoids
the setup exchange. Each new job still needs its own decision and receipt.

### What changes when the random file goes first

In the mixed-order results above the median random file took 44% longer
with compression enabled. In four of six rounds some bulk data had
already crossed the connection. How many bytes went first depended on
the compression setting. In the two rounds with the random file first,
it was faster with the option enabled.

We ran [96 further direct transfers](lan-random-first-2026-12-18.csv)
with the same peers and no cap. The five small jobs always preceded the
random file, which was now the **first large file** on each connection.
The other two files alternated order. The receiver verified every byte.

| 16 MiB input, random first | Off | On | Sender UDP bytes off | Sender UDP bytes on |
| --- | ---: | ---: | ---: | ---: |
| Pseudorandom bytes | 405.0 ms | 335.6 ms | 17,161,291 | 17,164,735 |
| Identical JSON lines | 184.0 ms | 44.3 ms | 17,169,154 | 4,078 |
| JSON with varying counts and sequence numbers | 190.3 ms | 64.5 ms | 17,168,696 | 541,776 |

For random input, the timing difference reversed and the ranges overlapped
(329–464 ms off, 293–474 ms on). There was no meaningful reduction in bytes.
The sender samples the input and sends it unpacked when it fails the size
test. These runs show no consistent speed advantage for either setting on
random data. The JSON files still benefited in both orders.

### Limited uplink

We repeated the same cases with a **1 MiB/s application payload limit**
on the sender. The limit counts bytes after compression. The limiter
permits a short initial burst. It does not emulate WAN latency or loss.

| 16 MiB input | Off | On | Sender UDP bytes off | Sender UDP bytes on |
| --- | ---: | ---: | ---: | ---: |
| Identical JSON lines | 15,786.5 ms | 76.4 ms | 17,164,861 | 4,059 |
| JSON with varying counts and sequence numbers | 15,790.2 ms | 517.9 ms | 17,164,839 | 541,955 |
| Pseudorandom bytes | 15,786.1 ms | 15,786.1 ms | 17,164,903 | 17,166,147 |

With this cap the repeated input finished **207× as fast**, the varying
records **30.5× as fast** and the random file took the same time. The
repeated file is an unusually favorable case. Its six compressed samples
ranged from 48.6 to 86.2 ms. Compression already existed in the library.
The new CLI flags make it available to programs and agents.

The [individual measurements](lan-2026-12-18.csv) cover both runs.
Each `connect` row starts a session, and `small0` through `small4` are its
five small jobs. All 192 deliveries reported a direct route to the intended
address and passed byte-for-byte verification.

### Reproduce on two devices

Start the [sender](../../crates/peerdrop/examples/lan-bench.rs) from the
project root, replacing `LAN_IP` with the receiver's LAN address. Use
private terminals you control for the two setup lines. Neither line contains
a token or private key. The first authorizes the synthetic benchmark only.

```sh
cargo run --release --locked -p peerdrop --example lan-bench -- LAN_IP 6 16 0
```

Start the [receiver](../../interop/python/bench_lan.py) on the other
computer with its own checkout. The comparison needs Python 3.14 or later
with `compression.zstd`. This workload can write about 576 MiB before the
temporary inbox is removed.

```sh
cd interop/python
uv run --frozen --python 3.14 python bench_lan.py
```

1. Give the first JSON line from Rust to Python on stdin. Give Python's
   response to Rust the same way. Keep both processes running.
2. Check that every job reports `direct` and `saved`, and that the receiver
   reports `verified: 96` and `byte_for_byte: true`. A false `same_address`
   means the final route used a different address on the authenticated peer.
   Separate those samples when measuring one interface.
3. The three numbers are rounds, file size in MiB and the file
   payload limit in MiB/s. Zero means unlimited. Use `6 16 1` for a paced
   comparison or `1 1 0` for a small check. Each round sends 16 files.
   For the order check, use `6 16 0 random-first`.

## Approval from an app or agent

The Windows CLI used to wait 300 ms between checks for a local answer.
It now starts at 5 ms, doubles the delay up to 300 ms and resets it after
each inspection. A person can still take the full time to decide.

The [approval benchmark](../../scripts/approval.py) starts a fresh command
to approve each 1 KiB file as soon as the server reports `asked`. It
measures from that event on the receiver, including process startup and
the local exchange. Offer creation, connecting and human decision time
are outside this interval. The baseline is the optimized build immediately
before the CLI approval changes, with the earlier transfer improvements
already in place. The updated build includes selection and label controls.

| From `asked` to | Before median | Updated median | Before p95 | Updated p95 |
| --- | ---: | ---: | ---: | ---: |
| Receiver starts taking files | 308.2 ms | 24.0 ms | 313.6 ms | 29.7 ms |
| Approval process exits | 330.2 ms | 45.6 ms | 337.5 ms | 55.3 ms |
| Receiver reports completion | 321.1 ms | 34.8 ms | 331.7 ms | 40.4 ms |

The receiver began work about 13 times as fast. A small file can arrive
before the separate approval process observes the acknowledgement. Each
build ran four blocks of five transfers in A–B–B–A–B–A–A–B order.
All 40 files matched. A separate check took a 1 KiB file and skipped an
8 MiB file. To compare two release binaries on a quiet machine, run
`python scripts/approval.py BEFORE AFTER`. The second binary needs
`approve --item`.

## Updated files

The [reuse benchmark](../../crates/peerdrop/benches/reuse.rs) uses two
native peers over loopback on Windows. Both revisions used the same
harness. It makes the sender's digest before the timer starts. The timer
includes connecting, sending, recovery and the receipt. UDP byte counts
here include **both directions**. Each row is the median of three runs.

| 64 MiB file | Base UDP bytes | Updated UDP bytes | Base time | Updated time |
| --- | ---: | ---: | ---: | ---: |
| First byte changed | 689,942 | 77,150 | 309 ms | 206 ms |
| Middle 1 MiB changed | 1,214,178 | 1,159,831 | 318 ms | 243 ms |
| Unchanged, with digest | 41,589 | 41,509 | 172 ms | 149 ms |
| Unrelated content | 69,116,006 | 69,101,336 | 966 ms | 1,035 ms |
| Different sender | 69,142,949 | 69,151,190 | 899 ms | 696 ms |

With a single large difference next to verified subtrees the receiver
requests both boundary proofs together. This reduced network use for the
first-byte edit by 8.9 times. The other sender still transferred the whole
file. Reuse of an unrelated file can cost extra local I/O.

## Large lists and browser storage

- **50,000 selected directories.** A Rust host selected all the IDs in
  reverse order. The median over three offers fell from 5.2 s to 0.6 s
  with 56 MiB peak heap on both builds. This measures manifest handling and
  selection with a sink that creates no directories.
- **3,000 browser names.** The [name selection benchmark](../../interop/web/bench-paths.mjs)
  builds the same set of distinct Unicode paths in Node. The median of five
  samples after warmup fell from 5,835.7 ms to 11.6 ms, about **503× as
  fast**. This includes adding accepted paths to the index. It excludes file
  contents, OPFS writes, browser startup and network time.
- **Browser file transfers.** An independent Chromium test sent 16 MiB of
  pseudorandom bytes through a loopback relay into OPFS. Two sets of three
  runs per version in A–B–B–A order verified all 12 SHA-256 digests.
  Median throughput was 7.35 MB/s before and 7.70 MB/s after. The native
  relay control also varied. This is insufficient evidence of a general
  throughput improvement. See [browser transport limits](browser-direct.md).

## Native transfers with the defaults

The [default performance check](perf.md) ran on Windows loopback with
40 small files of 1 KiB and ten bulk files of 32 MiB per invocation.
It measures the 95th percentile time to first byte for small files and
the median useful throughput for large files. Each row used the base,
the candidate, then the base again. The repeat reused the same binaries.
The later change to mDNS listeners is outside this kept-connection test.

| Series | Small files, p95 milliseconds | Bulk, decimal MB/s | Verdict |
| --- | --- | --- | --- |
| Initial | 52.5 / 40.5 / 38.2 | 95.3 / 122.9 / 123.2 | Noisy |
| Repeat | 31.0 / 34.8 / 37.2 | 101.9 / 113.5 / 110.6 | Within tolerance |

The two initial throughput controls differed by more than 20%. The
repeat passed the project's thresholds. These samples do not establish
a broad speedup for the default transfer mode.

For 1,000 files of 1 KiB each on Windows loopback, the first three-run
comparison went from 2,426 to 2,656 ms. An earlier run had been nearly
flat. To check for a slowdown, we ran four more blocks of two samples
per build, alternating which build ran first. These eight samples per
build include every outlier.

| Median | Base | Updated |
| --- | ---: | ---: |
| Receiver disk work alone | 1,864 ms | 1,843 ms |
| Full v2 send to disk | 2,591 ms | 2,511 ms |
| Range of full send times | 2,356–6,265 ms | 2,139–2,783 ms |

The differences are small compared with run-to-run variation. The
[many-file benchmark](many.md) includes durable writes. It does not
measure the CLI's initial folder walk. For retries, the [delivery check
benchmark](retry.md#retry-after-a-delivery-check) covers a partially
saved folder.

## Reproduce the local comparisons

Use the same benchmark source on both revisions. On the base revision copy
the current `paging.rs`, `reuse.rs` and `many.rs` into the matching bench
directory first. The [performance check](perf.md) supplies its own identical
timer on both revisions. It skips the artificial zero-delay sleep in both.

```sh
cargo bench -p peerdrop --bench paging -- --selected
cargo bench -p peerdrop --bench reuse -- --mib 64 --rounds 3
cargo bench -p peerdrop --bench many -- --files 1000 --rounds 2
python scripts/perf.py --base 452775e
node interop/web/bench-paths.mjs
```

For the old browser implementation, save the original
`interop/web/peer/opfs.js` as a temporary `.mjs` file and pass its file URL
to the current benchmark. The [Chromium procedure](browser-direct.md)
uses `--mib 16 --runs 3 --storage opfs` for these samples.
