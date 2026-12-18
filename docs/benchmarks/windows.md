# QUIC flow control

For [#34](https://github.com/Today20092/peerdrop/issues/34), measure how much the transport alone changes when one limit changes. Use [the release checklist](release-verification.md) for application and hardware results.

Run `cargo bench --locked -p peerdrop --bench windows` on an idle host. Keep stdout as CSV and record the commit, OS, CPU and route. The [benchmark](../../crates/peerdrop/benches/windows.rs) opens two direct iroh endpoints with relays disabled, using BBR3 and the initial 2/8/2 MiB [PeerDrop limits](../../crates/peerdrop/src/v2/persistent.rs). Every case starts a fresh connection, warms it with 1 MiB, then times 16 MiB total through the last verified byte and stream end. Four rounds alternate forward and reverse order. Compare each variation with the control of the same stream count.

The sender uses a 64 KiB block per stream. The receiver checks the value, length and uniqueness of each stream with one block per stream. A timeout (90 seconds per case), disconnect, missing stream or corrupt byte fails the run. The short test in `scripts/check.py` runs one round at 1 MiB without a speed assertion. The per-stream receive limit stays at or below 2 MiB even in the 8 MiB send experiment to preserve the guard against fragmented data under loss (noq#891).

The [route workflow](../../.github/workflows/routes.yml) repeats the experiment in a Linux network namespace with only loopback. Each direction crosses the queue once. Profiles are unshaped timing (0 ms), 50 ms RTT, 100 ms RTT, then 100 ms RTT with 1% random loss per direction. The job log includes all samples and queue counters. Check for drops even in the delay-only controls. Offloading can make one queue drop affect multiple packets. These simulations exclude real WAN path changes.

## Windows loopback, 18 December 2026

Ryzen 9 3950X, optimized build on `048c957` plus this benchmark. All [28 samples](windows-loopback.csv) passed. Medians average the two middle elapsed times.

| Streams | Send MiB | Connection receive MiB | Stream receive MiB | Median ms |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 2 | 8 | 2 | 149.1 |
| 1 | 1 | 8 | 2 | 150.2 |
| 1 | 2 | 8 | 1 | 153.7 |
| 4 | 2 | 8 | 2 | 153.4 |
| 4 | 8 | 8 | 2 | 152.0 |
| 4 | 2 | 1 | 2 | 150.2 |
| 4 | 2 | 8 | 1 | 149.4 |

The four-stream control ranged from 144.0 to 160.3 ms. Its 1.5 ms median difference from the larger send window fits inside that spread. Keep the defaults. This test includes byte checking and excludes file access, hashing, PeerDrop framing, receipts, dynamic session limits and competing transfers. It cannot explain Waft's folder times or establish a safe process memory budget.
