# Time to first byte

This benchmark measures where a small transfer to a nearby peer spends its time, from the send request until the sender holds the receipt that the file was saved and checked. It runs each case 30 times, with 1 KiB and with 1 MiB files:

- **Cold:** both peers are new in every trial: new keys, new nodes, an empty state and an empty receive folder. The sender finds the receiver by mDNS, connects, and sends.
- **Warm:** one connection stays open ([§4.2](../protocol/peerdrop-v2.md#42-streams-and-order)). It is opened before the first trial and is not timed. Each trial asks `Node::warm` for it, as an app does, and is one more transfer over it.

[`ttfb.json`](ttfb.json) holds every sample and the summaries. The code is [`ttfb.rs`](../../crates/peerdrop/benches/ttfb.rs).

## Run it

```sh
cargo bench -p peerdrop --bench ttfb -- --out ../../docs/benchmarks/NAME.json   # --trials N, --no-mdns
```

It takes about a minute. `--out` starts from `crates/peerdrop`. `--no-mdns` gives the sender the receiver's link in place of mDNS. `--mixed` times a small file behind four large ones instead: [scheduling.md](scheduling.md).

`cargo test` runs a short version. It checks the percentiles against worked examples. It then makes the sender wait 500 ms before it opens the file, in one cold trial and one warm trial. The run fails unless the 500 ms shows up in the first-byte phase, and in no other phase.

The bulk check sends 2 MiB over the same connection twice. On the second send it waits before opening the file and after each MiB. Each wait lasts 500 ms longer than the first transfer's receipt phase. Both sends must finish within their 30-second limits. The second receipt phase must include at least one wait and show a lower transfer rate. The speed comparison in CI uses separate [fixed workloads and tolerances](perf.md).

## Phases

Both peers run in one process, so one monotonic clock (`Instant`) times every phase.

| Phase | From | Until |
| --- | --- | --- |
| Discovery | The send request | mDNS shows the receiver. It includes starting the sender's node. Cold only |
| Connection | Discovery | Both peers said `hello`. Cold only |
| First byte | Connection, or the request when warm | The receiver holds the first byte of the file: its first progress event |
| Receipt | First byte | The sender has the result: the receiver saved the file, synced it, and checked its digest |

**Startup** is the request until the first byte. **Total** is the request until the receipt.

The receiver accepts every offer at once, in code. No person answers, so no approval time is in any phase.

A trial that has not ended after 30 seconds is a timeout. A trial that ends without the file saved is a failure. Both are counted apart and left out of the times.

## Results

Wi-Fi network, both peers on one PC, optimised build (`cargo bench`), 30 trials of each kind, no timeouts and no failures:

| Peers | File | Startup median | Startup p95 | Total median | Total p95 |
| --- | --- | --- | --- | --- | --- |
| Cold | 1 KiB | 96.1 ms | 111.5 ms | 102.1 ms | 117.8 ms |
| Cold | 1 MiB | 109.3 ms | 134.0 ms | 123.3 ms | 148.9 ms |
| Warm | 1 KiB | 25.6 ms | 40.4 ms | 31.3 ms | 47.3 ms |
| Warm | 1 MiB | 34.4 ms | 40.2 ms | 66.1 ms | 91.3 ms |

Each phase, median / p95 in ms:

| Peers | File | Discovery | Connection | First byte | Receipt |
| --- | --- | --- | --- | --- | --- |
| Cold | 1 KiB | 36.5 / 43.1 | 32.0 / 41.0 | 27.2 / 39.6 | 5.8 / 6.9 |
| Cold | 1 MiB | 33.5 / 58.0 | 39.8 / 46.9 | 36.0 / 46.4 | 14.2 / 16.1 |
| Warm | 1 KiB | – | – | 25.6 / 40.4 | 6.0 / 8.1 |
| Warm | 1 MiB | – | – | 34.4 / 40.2 | 26.5 / 54.8 |

- **A kept connection saves about 70 ms**: the discovery and the connection, two thirds of a cold start.
- **The first byte takes 25 to 35 ms even on an open connection.** That is the offer, its answer, and the receiver's preparation before it reads. With 1 KiB, it is most of a warm transfer. Look here first to make small transfers faster.
- A p95 is the 29th of 30 sorted values, so one slow trial moves it.

## The setup

| What | This run |
| --- | --- |
| Device | One desktop PC: AMD Ryzen 9 3950X, 40 GB of memory, Windows 11 Pro |
| Network | The PC's Wi-Fi network, for mDNS. Both peers are on the PC, so the packets never leave it |
| Build | `cargo bench`, the optimised profile, rustc 1.100.1, commit `b0d8bc3` of branch `v2/52` |
| Load | Run through the project's runner: below-normal priority, on 16 of 32 threads, with other work on the PC |

**Cache reset.** Each cold trial starts from nothing that an earlier trial left: new keys, so neither iroh nor mDNS knows the peer, and a new temporary folder for the state and for the received files. The operating system's file cache is not emptied: the sender writes each file just before it sends it, so the file is read from memory. That is also what happens when a person sends a file that they just made.

## What it does not cover

- **Other devices and networks are not measured.** Only this PC was there. Two devices on a real LAN add the time of the radio or the cable to the connection and every round trip; a phone or a slow disk adds to the receipt.
- A person who answers the offer. Their time is not part of these numbers.
- Lookup and relays over the internet, and the browser and Python peers.

## The samples

`ttfb.json` holds `samples`, one for each trial, and `summaries`, one for each kind. A sample has only numbers and words: the kind of peers, the file size, the outcome, and each phase in microseconds (`null` where there is none). It has no ids, addresses, links, tokens or file names.

## Asking for the networks, 18 December 2026

The 25 ms to the first byte on an open connection was mostly not the offer. Whether a path is local (§9.1) asked the system for its network cards, four to five times for each transfer, and each answer read a file or more for each card: 46,000 files opened for 73 transfers on a PC with nine cards (Docker, a VPN). `Lan::now` now keeps an answer for one second. A node looks again each second anyway to keep its sockets on their networks, so a network that goes counts as local for at most one second longer. Since 25 December 2026 it keeps the answer for 100 ms: with one second, a `local_only` transfer noticed late that its network was gone.

`ttfb --perf` (warm, one connection), the same Dell as in [many.md](many.md#open-files-on-linux-18-december-2026), before and after, medians of 40 transfers of 1 KiB and 10 of 32 MiB:

| Temporary folder | 1 KiB first byte | 1 KiB total | 32 MiB rate |
| --- | ---: | ---: | ---: |
| Memory, before (two runs) | 22.7 and 41.4 ms | 23.7 and 44.1 ms | 306 and 299 MB/s |
| Memory, after (three runs) | 1.7 ms | 1.9 to 2.0 ms | 298 to 314 MB/s |
| SSD, before (two runs) | 67.4 and 68.2 ms | 88.0 and 88.5 ms | 154 and 151 MB/s |
| SSD, after (two runs) | 17.8 and 18.1 ms | 39.3 and 39.7 ms | 137 and 155 MB/s |

A fourth run in memory, taken while the PC was short of memory, gave 2.6 ms and 39 MB/s and is left out. What is left on the SSD is about ten syncs for each file: two for the record before `accept`, two for the folder of unfinished files, one for the data, two for the intent, one for the name and two for the record after. Whether some can go is a question of what must last through a power cut (§8.4, §9.3), and is not decided here.

## Reusing an outbound connection, 26 December 2026

[All 40 observations](ttfb-link-windows-2026-12-26.json) on the same Windows 11 desktop
(Ryzen 9 3950X), optimized build, with generated files and no mDNS.
Run `cargo bench --locked -p peerdrop --bench ttfb -- --no-mdns --trials 10`.
Each transfer had a 30 s deadline. No failures, timeouts or exclusions.

| File | Connection | Saved | First byte median / p95 | Receipt median / p95 |
| --- | --- | ---: | ---: | ---: |
| 1 KiB | New | 10/10 | 22.8 / 33.6 ms | 28.9 / 39.0 ms |
| 1 KiB | Open | 10/10 | 5.1 / 5.6 ms | 10.8 / 12.7 ms |
| 1 MiB | New | 10/10 | 27.2 / 34.3 ms | 46.2 / 50.9 ms |
| 1 MiB | Open | 10/10 | 7.1 / 8.3 ms | 22.5 / 39.7 ms |

On loopback the open connection avoided a second handshake. Cold runs went first.
With ten samples per case, p95 is the slowest observation. Use this as a local
check only. It measures neither discovery nor a change of network.

In the [Rust binding](../../crates/peerdrop/src/node.rs), one connect call filters
hints before lookup. Names get at most five seconds or half the remaining budget,
whichever is shorter. The remaining time bounds one iroh dial with the eligible
addresses. Iroh schedules the paths. The [two-slot race](../../interop/python/tests/test_route_selection.py)
is a simulation. Its stagger and timeout are test inputs.

Since #177 the node keeps that session and lets go of it itself:
[when it goes](../../crates/peerdrop/README.md#send-several-jobs-to-the-same-peer).
The [route test](../../crates/peerdrop/tests/routes.rs) supplies a silent hint beside
a usable one. One session makes one offer. After restarting the receiver it opens
a new connection and checks the earlier delivery ID. The receiver reports one
saved file and sees no second offer. An unknown result still needs a decision
before another copy.

## The session that a node keeps, 31 December 2026

[All 120 observations](ttfb-warm-windows-2026-12-31.json) with #177, on another
Windows 11 PC (Intel(R) Core(TM) i5-10400F CPU @ 2.90GHz), no mDNS. Each open trial asked `Node::warm` for the session,
which is part of its time. The build is optimized but has debug assertions
on, so the file says `debug`: only such a build has the switch that keeps both peers
on the loopback address. No failures, timeouts or exclusions.

```sh
PEERDROP_TEST_LOOPBACK=1 CARGO_PROFILE_BENCH_DEBUG_ASSERTIONS=true \
  cargo bench --locked -p peerdrop --bench ttfb -- --no-mdns --trials 30
```

| File | Session | Saved | First byte median / p95 | Receipt median / p95 |
| --- | --- | ---: | ---: | ---: |
| 1 KiB | New | 30/30 | 15.2 / 19.5 ms | 24.1 / 28.5 ms |
| 1 KiB | Kept | 30/30 | 5.1 / 8.5 ms | 13.9 / 17.3 ms |
| 1 MiB | New | 30/30 | 16.9 / 20.4 ms | 29.0 / 34.4 ms |
| 1 MiB | Kept | 30/30 | 7.7 / 11.7 ms | 19.4 / 23.7 ms |

Here a kept session saves about 10 ms. The time from new to first byte includes
starting the sender's node. Loopback has almost no round trip, so this says
nothing about a real network. The trials follow each other at once, so none includes the sign of
life that a peer is asked for 5 seconds after its last one.
