# One large file over a long way

Measured on 25 December 2026, for [#34](https://github.com/Today20092/peerdrop/issues/34). Base revision `a83f45e`.

**The limit.** One data stream may hold 2 MiB on its way ([why](windows.md)), so it brings at most 2 MiB for each round trip: 20 MiB/s at 100 ms, whatever the network allows. The first copy of a file had one stream.

**The change.** Nothing in the protocol changed, and older versions work with newer ones.

- A transfer has up to 8 streams, not 4, when the round trip is 20 ms or more. Nearer peers keep 4: with 8, a folder of 10 MiB files took about a sixth longer on loopback.
- The sender reads a file of 8 MiB or more for its BLAKE3 digest before the first offer, when the round trip is 20 ms or more. The receiver then asks for it in ranges over all streams (§7.4). This takes at most a quarter of the time that one stream would need. It also took at most 15 s, until [a longer read could go on](#files-that-take-longer-than-15-s-to-read). It is skipped when there are files enough for every stream, and with compression, which ranges do not have.

An offer to a far peer therefore now holds the digest of a large file. A receiver that declines has seen it, beside the name and size.

## Simulated results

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

The simulation did not cover a real long-distance connection, a relay, a phone or a slow hard disk. [Real links](#real-links) are reported apart. A transfer may now hold 16 MiB in each window, where it held 8.

## Files that take longer than 15 s to read

Measured on 31 December 2026, for [#291](https://github.com/Today20092/peerdrop/issues/291). Base revision `779af8eb`.

**The problem.** A receiver ends a session in which a new peer offers nothing for 30 s, so the first read stopped after 15 s. A file that takes longer to read lost its digest, had one stream, and had been read in vain.

**The change.** After 15 s, `peerdrop send` compares its pace with the quarter of the one-stream time. If the read will end within that, the sender closes the session, reads on, and connects again. If not, it gives up as before. An app gets the same from `Outboards::digest_far`.

- Nothing changed on the wire, and the receiver needs no update: here it ran the base revision. The read never keeps its session open longer than 15 s.
- A send with a spoken code keeps the limit, because the code lets the sender in once. So does `fetch`, where the peer that serves reads the file.
- The command says once on stderr that it is reading, after 3 s.
- A file that went with a digest gets one in every later attempt too, however long the read takes and however near the peer is. What came in ranges counts for nothing without it. A retry had 2 s for that, so a larger file would have started again each time.

A Dell desktop from 2013 was both peers: Core i5-4460, 8 GB of memory, SATA SSD (Patriot P210), Linux in Docker, `tc netem` on loopback with a round trip of 100 ms. The file cache was emptied before each run. Base and new alternated, with [`x-striped`](../protocol/extensions/x-striped.md) as a third in the same rounds. Every file arrived with the right SHA-256. Times are from process start to exit, with the receipt.

| File | Runs of each | Before | After | First byte, before | First byte, after |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 GiB | 3 | 14.1 s (13.6–19.0) | 14.2 s (13.8–14.2) | 4.3 s | 4.3 s |
| 6 GiB | 2 | 393.6 and 397.2 s | 139.4 and 142.4 s | 15.3 s | 22.9 s |
| 20 GiB, larger than the memory | 1 | 1,268.3 s | 489.9 s | 15.3 s | 83.4 s |

The 1 GiB file is read in 4 s, so nothing changes for it. The load before a run was 0.4 to 3.0 on four cores, and no run was left out. This is one computer and one SSD. A slow hard disk, a relay and a real long-distance link were not measured.

### When the transfer breaks

A retry reads the file again before its offer. It still ends sooner, because the rest comes over several streams. The same computer and round trip, with 6 GiB and an empty file cache before each half. The sender was killed when half of the file had gone, and `peerdrop retry` ran 40 s later. The receiver ran `main` each time. Every file arrived with the right SHA-256.

| Sender | Runs | Until the cut | Retry | Of that, before the offer | Kept from the first part |
| --- | ---: | ---: | ---: | ---: | ---: |
| `main` at `c96b8453` | 2 | 204.8 and 196.6 s | 204.6 and 214.0 s | 2.3 s | 3.26 and 3.25 GB |
| This change | 2 | 71.2 and 68.2 s | 96.1 and 103.4 s | 22.7 and 28.3 s | 3.26 and 3.27 GB |
| This change, but the retry gets 2 s to read | 1 | 70.2 s | 407.4 s | 2.3 s | Nothing |

- **What a retry costs:** one more read of the whole file, here 23 to 28 s for 6 GiB. Each further attempt costs the same again, also the ones that `send` makes by itself.
- **The last row** is why every attempt now reads to the end. The file had come in ranges, and without its digest it started again over one stream.
- Short tests of other work, of 2 to 25 s, overlapped two of these runs: the last half minute of the 103.4 s retry, and the first minute before the cut at 196.6 s. A log of the load every 10 s shows little of them, so the runs stayed in.
- Five earlier runs were dropped and repeated, because builds and tests of other work ran beside them, or could not be told apart from the measurement. They gave the same picture: 205 and 211 s for `main`, 85 and 87 s for this change, and 404 s for the last row.

## Real links

**What the real links say so far.** They all have a direct round trip of 12 ms or less.

| Question | Answer |
| --- | --- |
| Does BBR3 still hold? | Nothing here speaks against it. [CUBIC was no faster](#8-streams-and-bbr3-on-a-real-link) between two homes. The spread of the runs is larger than the difference. |
| Do 8 streams still hold? | **Not shown on a fast link.** PeerDrop uses 4 below 20 ms, and 8 were no faster there. Over the public relay it used 8, but the relay's own rate was the limit. |
| Does an interrupted transfer go on? | Yes, direct with and without a VPN: see [30 December](#two-homes-with-and-without-the-vpn). |
| What is still missing? | A direct link of 80 ms or more, and this set on a phone. |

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

### Two homes, with and without the VPN

On 30 December 2026 the same two homes ran a build of `40051f67`. It never asks the router to open a port, so that nothing changed in the other home, and it has switches for the tests below. Otherwise it is `main`. Its version still reads 0.3.1. Other work ran on the first computer, at times up to 93% of its processor. No firewall rule was added.

The `--short` set, one run a cell. "Over the VPN" is direct over Tailscale under `auto`. Without it, the test build had only the socket of the home network, so Tailscale could not carry anything:

| Workload | Over the VPN | Without the VPN |
| --- | ---: | ---: |
| Send 1 file of 8 MiB | 1.8 s | 4.4 s (4.5 and 4.8 s in later runs) |
| Send 1,000 files of 8 KiB | 4.2 s | 8.4 s |
| Fetch 1 file of 8 MiB | 1.5 s | 4.2 s |
| Go on with a send of 16 MiB killed about halfway | 5.9 and 4.9 s | 15.0, 14.8, 60.8 and 6.0 s |
| Final round trip | 7–8 ms | 5–7 ms, and 40–43 ms in two of the retries |

The [official command](links/52b829b983dea43f.json) ran the same set once under `direct_only`: 0.5 s, 2.5 s, 0.6 s and 4.9 s.

- **Two routers in between are no obstacle under `auto`.** All ten transfers without the VPN began on the public relay and found a direct way. Where the time of the change was recorded, that took 1.8 to 3.9 s after the first path. Most of the extra time is this wait: until then the relay carries the files, at about 0.04 MB/s.
- **A retry goes on.** The receiver had kept 8.3 to 9.1 MB of the 16.8 MB, and one file with the right SHA-256 arrived. One more run is not in the table: the script had killed that send after 16 KiB. The second retry over the VPN moved to a direct way outside it. About 4 to 5 s of each retry is the wait for acceptance ([why](real-network.md#a-retry-right-after-a-kill)).
- **One transfer left its direct way.** In the retry of 60.8 s the path was direct after 3 s, went back to the relay at 18 s and was direct again at 60 s. The cause is not known.

Files of the full set, with the official command under `direct_only`, so over Tailscale:

| [Report](links/8da3e86d43c02667.json) | 400 MiB send | 200 MiB send | 60 MiB send | 24 × 10 MiB send | 200 MiB fetch | Final round trips |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Direct over Tailscale | 24.547 s | 13.454 s | 2.654 s | 27.525 s | 54.564 s | 6–8 ms |

All five were slower than [two days before](#two-homes-over-a-vpn). The first computer was building other programs, so these runs do not show whether PeerDrop, the line or that load is the cause. The 200 MiB fetch was slow on both days. The upload of the second home may be its limit. That was not measured.

### Between two homes over the public relay alone

The test build had no IP socket here, so only `use1-1` or another public relay of n0 could carry it. Round trip 82 to 108 ms, no packet declared lost, one run each. An earlier interrupted send is left out: the script had killed it when only 164 KB had arrived.

| Workload | Time |
| --- | ---: |
| Send 1 file of 8 MiB | 196.9 s |
| Send 1,000 files of 8 KiB | 203.2 s |
| Fetch 1 file of 8 MiB | 207.1 s |
| Go on with a send of 16 MiB, of which the receiver had kept 5,505,024 bytes | 273.9 s |

That is about 0.04 MB/s each way. Small and large files take equally long, because the relay sets the pace. More in [How fast is a relay?](relay.md).

### 8 streams and BBR3 on a real link

Between the same homes, direct over Tailscale with a round trip of 6 to 9 ms, and 46 ms at the end of the slowest CUBIC run: 24 files of 2 MiB, three runs of each, in a changing order. The build has a switch for the streams and the congestion control.

| | Runs | Median | Packets declared lost |
| --- | --- | ---: | --- |
| BBR3, 4 streams (what PeerDrop does here) | 1.7, 1.9, 2.3 s | 1.9 s | 152, 494, 195 of about 42,000 |
| BBR3, 8 streams | 1.7, 2.3, 12.0 s | 2.3 s | 224, 36, 9 |
| CUBIC, 4 streams | 1.9, 2.4, 4.1 s | 2.4 s | 485, 284, 100 |

Three runs with this spread show no winner. They give no reason to change either choice, and they say nothing about 80 ms or more.

## Measure a real link

Use two computers you control, with at least 1 GiB free in each temporary folder. Put the same version of the CLI on both. The initiating CLI needs the `packets` trace event. Set up a noninteractive SSH host name for the other computer, which can run Linux, macOS or Windows. It needs uv, or another Python 3.11 that you name with `--there-python python`. The script travels over SSH and is not saved there. From the repository root, replace `HOST` and the two executable paths below. The remote path starts in the SSH user's home folder.

```sh
uv run --frozen --project interop/python python scripts/real_network.py HOST --here target/release/peerdrop --there bin/peerdrop --report docs/benchmarks/links
```

By default both peers restrict traffic to the local network. Add `--route-policy direct_only` for a direct connection beyond it, or `--route-policy auto` to allow public lookup and relays. A relay can carry over 1 GiB in this test. Run it only where that traffic is welcome. The route in each row is the final observed path.

**On a slow or shared connection, add `--short`.** It moves about 40 MiB, not 1.1 GiB: one file of 8 MiB, 1,000 files of 8 KiB, a fetch of 8 MiB, and a send of 16 MiB that is killed in the middle. `retry` then goes on with it. That row counts only the retry, and `resumed_bytes` is what the receiver had kept.

Without `--short`, the command sends 400, 200 and 60 MiB, sends 24 files of 10 MiB, then fetches 200 MiB. Each transfer gets new homes and a new connection. Timing covers the CLI invocation through exit. The command checks the saved paths and SHA-256 of every generated file outside the timer. Any mismatch stops the run without a report.

`rtt_ms` is the last round trip in whole milliseconds. `client_sent` and `client_lost` count QUIC packets sent and declared lost by the initiating computer. For a fetch that computer is the receiver, so the counts mostly describe the return traffic. Late packets can still arrive.

`client_sha256` and `server_sha256` identify the two executables, even when they print the same version. `contract_blake3` identifies the protocol files of the checkout running the measurement. The [contribution guide](../../CONTRIBUTING.md#contribute-a-transfer-measurement) explains how to share the one result file.

## Repeat it

```sh
cargo build --locked --release -p peerdrop-cli --bin peerdrop
sudo unshare --net scripts/far-copy.sh target/release/peerdrop
```

[`far-copy.sh`](../../scripts/far-copy.sh) fails when 200 MiB takes 10 s or more at 100 ms, which one stream cannot beat. The base needed 12.2 s and the new version 3.4 s. The [route workflow](../../.github/workflows/routes.yml) runs it when the stream limits change.
