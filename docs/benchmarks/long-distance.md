# One large file over a long way

Measured on 25 December 2026, for [#34](https://github.com/Today20092/peerdrop/issues/34). Base revision `a83f45e`.

**The limit.** One data stream may hold 2 MiB on its way ([why](windows.md)), so it brings at most 2 MiB for each round trip: 20 MiB/s at 100 ms, whatever the network allows. The first copy of a file had one stream.

**The change.** Nothing in the protocol changed, and older versions work with newer ones.

- A transfer has up to 8 streams, not 4, when the round trip is 20 ms or more. Nearer peers keep 4: with 8, a folder of 10 MiB files took about a sixth longer on loopback.
- The sender reads a file of 8 MiB or more for its BLAKE3 digest before the first offer, when the round trip is 20 ms or more. The receiver then asks for it in ranges over all streams (§7.4). This takes at most a quarter of the time that one stream would need, and at most 15 s. It is skipped when there are files enough for every stream, and with compression, which ranges do not have.

An offer to a far peer therefore now holds the digest of a large file. A receiver that declines has seen it, beside the name and size.

## Results

The `peerdrop` command on both sides: process start to exit, with the receipt that the file was saved. Linux in Docker on a Ryzen 9 3950X with 8 threads, files on a memory disk, `tc netem` on loopback. Base and new alternated. Every file arrived with the right SHA-256.

| Round trip, loss | Input | Runs of each | Before, median | After, median | Times |
| --- | --- | ---: | ---: | ---: | ---: |
| 100 ms | 400 MiB | 5 | 23.3 s | 5.8 s | 4.0 |
| 200 ms | 200 MiB | 3 | 24.7 s | 5.9 s | 4.2 |
| 100 ms, 1% each way | 200 MiB | 3 | 18.7 s | 4.5 s | 4.2 |
| 50 ms | 200 MiB | 3 | 6.1 s | 3.5 s | 1.7 |
| 24 ms | 200 MiB | 3 | 3.1 s | 2.2 s | 1.4 |
| 100 ms, 100 Mbit/s | 60 MiB | 2 | 7.8 s | 6.8 s | 1.2 |
| 100 ms | 24 files of 10 MiB | 3 | 4.7 s | 3.8 s | 1.2 |
| 100 ms, `fetch` | 200 MiB | 2 | 12.2 s | 3.8 s | 3.2 |
| 0 ms | 200 MiB | 10 | 1.5 s | 1.5 s | 1.0 |
| 0 ms | 24 files of 10 MiB | 7 | 2.3 s | 2.4 s | 1.0 |

The last two rows are within the spread of the runs.

**The next limit** is not the windows: 16, 32 and 64 streams were no faster than 8. At 0 ms, both peers and the simulated network on one processor reach about 130 MiB/s.

**Tried and dropped:** 16 to 64 streams, ranges of 4 to 8 MiB, and CUBIC in place of BBR3 (a little faster without loss; not measured with it).

The simulation did not cover a real long-distance connection, a relay, a phone or a slow hard disk. A transfer may now hold 16 MiB in each window, where it held 8.

## Real links

On 28 December 2026 UTC, a Windows 11 client and an Ubuntu 26.04 server on different computers completed all five workloads twice. Both ran optimized builds reporting 0.2.0. The client included the new packet counters. The server was the published Linux binary. Each cell below is one observation, with other work running on both computers.

| Temporary storage at the client | 400 MiB send | 200 MiB send | 60 MiB send | 24 × 10 MiB send | 200 MiB fetch | Final round trips |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [SSD](links/6450e8b42e81e8e2.json) | 6.413 s | 4.596 s | 0.706 s | 4.873 s | 3.384 s | 1–6 ms |
| [Hard disk](links/581e8286a45061cf.json) | 7.758 s | 2.453 s | 0.910 s | 5.321 s | 9.200 s | 2–6 ms |

All ten ended direct under `local_only`.

### Two homes over a VPN

Two Windows 11 computers on different home networks ran the same optimized build on 28 December 2026 UTC. Under `direct_only`, each connection used the shared address in the link. Tailscale reported a direct connection between the homes at the start and end of the run.

| [Report](links/bb1c9c55873fd2fe.json) | 400 MiB send | 200 MiB send | 60 MiB send | 24 × 10 MiB send | 200 MiB fetch | Final round trips |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Direct over Tailscale | 11.656 s | 5.421 s | 1.849 s | 7.212 s | 41.033 s | 5–9 ms |

The four sends used four streams each. All five transfers saved the expected files. The 200 MiB fetch took over seven times as long as the send in the other direction. This single run cannot tell us why. It leaves the case where Tailscale itself needs a relay untested.

The test used `real_network.py` on both computers. A PowerShell launcher started the Windows peer over SSH in a temporary directory. The workload generator, timers, hash checks and report writer were unchanged.

### A private relay on the same LAN

The same two computers ran the workloads again with `private_only`. A separate Linux network namespace gave the receiving service only a loopback interface. An SSH tunnel carried the relay's TLS traffic between the computers. The relay ran on the Linux host with its rate and volume limits off. A fresh `peerdrop doctor` report counted one relay connection and no direct connection or switch to direct for each transfer.

| [Report](links/4e53fd097f7175ea.json) | 400 MiB send | 200 MiB send | 60 MiB send | 24 × 10 MiB send | 200 MiB fetch | Final round trips |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Private relay | 112.983 s | 55.548 s | 2.535 s | 69.737 s | 10.075 s | 3–10 ms |

The five transfers saved the exact files. These are single observations under varying load. The tunnel adds work and can hide packet loss from the transport. Neither throughput nor the zero losses reported by the client describe a public relay.

We still need a direct link at 80 ms or more and a phone. At the short round trips measured here the direct sender normally uses four streams. These samples cannot tell us whether eight streams or BBR3 improve a real long-distance transfer. Keep the simulated results separate until there is a comparison on such a link.

## Measure a real link

Use two computers you control, with at least 1 GiB free in each temporary folder. Install uv and build the same version of the CLI on both. The initiating CLI needs the `packets` trace event. Set up a noninteractive SSH host name for the other computer, with a Unix shell, `mktemp`, `scp` and `uv` on its path. From the repository root, replace `HOST` and the two executable paths below. The remote path starts in the SSH user's home folder.

```sh
uv run --frozen --project interop/python python scripts/real_network.py HOST --here target/release/peerdrop --there bin/peerdrop --report docs/benchmarks/links
```

By default both peers restrict traffic to the local network. Add `--route-policy direct_only` for a direct connection beyond it, or `--route-policy auto` to allow public lookup and relays. A relay can carry over 1 GiB in this test. Run it only where that traffic is welcome. The route in each row is the final observed path.

The command sends 400, 200 and 60 MiB, sends 24 files of 10 MiB, then fetches 200 MiB. Each transfer gets new homes and a new connection. Timing covers the CLI invocation through exit. The command checks the saved paths and SHA-256 of every generated file outside the timer. Any mismatch stops the run without a report.

`rtt_ms` is the last round trip in whole milliseconds. `client_sent` and `client_lost` count QUIC packets sent and declared lost by the initiating computer. For a fetch that computer is the receiver, so the counts mostly describe the return traffic. Late packets can still arrive.

`client_sha256` and `server_sha256` identify the two executables, even when they print the same version. `contract_blake3` identifies the protocol files of the checkout running the measurement. The [contribution guide](../../CONTRIBUTING.md#contribute-a-transfer-measurement) explains how to share the one result file.

## Repeat it

```sh
cargo build --locked --release -p peerdrop-cli --bin peerdrop
sudo unshare --net scripts/far-copy.sh target/release/peerdrop
```

[`far-copy.sh`](../../scripts/far-copy.sh) fails when 200 MiB takes 10 s or more at 100 ms, which one stream cannot beat. The base needed 12.2 s and the new version 3.4 s. The [route workflow](../../.github/workflows/routes.yml) runs it when the stream limits change.
