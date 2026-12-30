# Two computers on a real network

Measured on 27 December 2026 for [#34](https://github.com/Today20092/peerdrop/issues/34), with the `peerdrop` command on both sides. The samples are in [the CSV](real-network-2026-12-27.csv).

**What is real here and what is not.** The LAN and relay results crossed a home network between two computers. The two slower networks are simulated on one computer. Only one phone has crossed the internet.

## The budgets

These are the control for later work on speed (#35 to #38). A change that breaks one needs a reason.

| Budget | Limit | Highest here |
| --- | ---: | ---: |
| Memory of one process, any size of file | 128 MiB | 83 MiB |
| Memory of one process, 25,000 items | 128 MiB | 72 MiB |
| Memory of one process, 249,000 items | 600 MiB | 475 MiB |
| 10,000 files of 1 KiB, LAN, to Linux | 10 s | 5.1 s |
| 25,000 empty folders, LAN, to Linux | 15 s | 7.6 s |
| 249,000 empty folders, LAN, either way | 5 min | 4.0 min |
| Of a line of 100 Mbit/s, for a file of 1 GiB | 80% | 84% |

Memory is the peak resident size of the whole process. The thresholds in [release verification](release-verification.md) count the heap only, so the two do not compare.

## LAN

A Windows 11 PC (Ryzen 9 3950X, SSD) on Wi-Fi and an Ubuntu PC (i5-4460, 8 GB, SATA SSD, ext4) on a cable. Route `local_only`. The PC ran the command each time: `send` writes on Linux and `fetch` writes on Windows. The time runs from the start of the command to its exit, when all is saved. Three samples of each, median and range:

| Input | `send` to Linux | `fetch` to Windows |
| --- | ---: | ---: |
| 1 file of 1 GiB | 23.9 s (23.1–26.8) | 20.1 s (16.5–21.7) |
| 10,000 files of 1 KiB | 4.9 s (4.6–5.1) | 19.7 s (16.5–27.1) |
| 64 files of 8 MiB | 9.3 s (8.7–9.7) | 6.0 s (5.8–8.0) |
| 2,000 files of 128 KiB | 4.4 s (4.3–6.5) | 7.0 s (6.7–16.1) |
| 25,000 empty folders | 7.1 s (6.1–7.6) | 20.0 s (17.6–20.8) |
| 249,000 empty folders | 118 s (111–119) | 215 s (197–242) |
| Two at once: 64 × 8 MiB | 11.6 s (7.9–12.9) | 9.1 s (8.8–9.5), 2 samples |
| Two at once: 2,000 × 128 KiB | 6.2 s (3.8–8.8) | 7.4 s (6.9–7.6) |

- **Tiny files wait for the disk, not for the network.** The same 10,000 files take four times as long when Windows writes them.
- **Wi-Fi varies.** Differences under about a third say nothing with three samples.

### What this run found

| Problem | Before | After |
| --- | --- | --- |
| Empty folders were made one by one, each with its own disk sync | 25,000 took 95.6 s; 249,000 ended `unconfirmed` after 655 s | 7.1 s and 118 s ([#246](https://github.com/Today20092/peerdrop/pull/246)) |
| Two programs that save into one folder on Windows could lose a file, reported as failed | 4 of 14 runs | 0 of 14 ([#262](https://github.com/Today20092/peerdrop/pull/262)) |
| `check` advised a plain retry where the receiver cannot know if it saved the file | The retry ended `unconfirmed` | It asks the person to approve a second copy ([#260](https://github.com/Today20092/peerdrop/pull/260)) |

The third missing `fetch` sample above is one of those four runs. It is in the CSV as `FAILED`.

## Killed in the middle

Both programs were killed when half of the file had arrived, then started again.

| File | Direction | Held at the cut | The retry took |
| --- | --- | ---: | ---: |
| 1 GiB | `send` | 553,864,730 bytes | 12.6 s |
| 1 GiB | `fetch` | 561,689,619 bytes | 22.9 s |
| 2 GiB | `fetch` | 1,106,215,769 bytes | 43.2 s |
| 50 GiB | `send` | 26,871,503,550 bytes | 856.6 s |
| 50 GiB | `fetch` | about half | about 30 min |

Every file had the right SHA-256, and no second copy appeared. The 50 GiB `fetch` wrote to a hard disk. The script ran out of its two hours while it checked that file, so its times come from the dates of the files, its memory is not known, and the SHA-256 of both copies was compared by hand. It and the 1 GiB rows are not in the CSV. The 50 GiB `send` held at most 28 MiB of memory at the sender and 39 MiB at the receiver.

A `send` whose receiver was killed needs a person: the receiver cannot prove that it did not save the file (§9.3), so the retry used `--accept-copy`.

## A phone on mobile data

One run on 27 December 2026: a Galaxy S25 Ultra on a mobile network, and the Ubuntu PC behind the router at home. [Every step](real-network-phone-2026-12-27.json). The programs came from the branch of [#246](https://github.com/Today20092/peerdrop/pull/246) (`4eb09e16`), so before #260 and #262 and the other changes that `main` got later that day. **It is not a run of the release candidate.**

| What | Result |
| --- | --- |
| Fetch 100 MiB | 6.7 s |
| Fetch 2,000 files of 1 KiB | 3.9 s |
| Fetch 25,000 empty folders | 7.5 s |
| Fetch and send 20 MiB with the VPN still on | 2.6 s and 6.6 s. The files did not take the VPN |
| Send 60 MiB, killed after 6 s, then `retry` | Arrived with the right SHA-256, went on from 11,829,248 bytes, no second copy. The retry took 59.6 s |
| Fetch 100 MiB, killed in the middle | **Not tested.** It was done after 5.7 s, before the kill at 6 s |
| `direct_only`, fetch and send, three times each | **6 of 6 found no way** (`no_route` after 30 to 33 s) |

- **The default finds a direct way.** Each transfer that arrived ended on a direct IPv4 path. The reply names only the last path, so the first bytes may have gone over a relay.
- **`direct_only` did not work between these two networks.** That is what the policy costs: it runs without any relay, and only a relay can help two peers behind routers to find each other ([§5.1](../protocol/peerdrop-v2.md)).
- **About half of the slow retry is a wait.** [Section 9.4](../protocol/peerdrop-v2.md) allows one attempt of a delivery at a time. Up to release 0.3.1, the Rust peer waited about 30 s for the old connection to time out. Section 9.4 sets no time for this wait. Since #353 the wait is [4 to 5 s](#a-retry-right-after-a-kill) at 50 ms. At 200 ms with 1% loss it is 5 to 6 s for a `send` and 9 to 12 s for a `fetch`. The times below are from before that change. In a container at 20 Mbit/s with a 50 ms round trip, an immediate retry took 53.0 s, including 29.7 s before acceptance. Retrying after 40 s took another 23.5 s. A killed `fetch` waited 30.1 s for acceptance.

## Retrying after a process dies

**An immediate retry finished sooner.** Waiting 40 s made acceptance look faster but delayed the file. The first two times below start when the retry command starts. The last two include the wait and start when the original process died.

| Release | Retry | Send accepted | Fetch accepted | Send finished | Fetch finished |
| --- | --- | ---: | ---: | ---: | ---: |
| 0.3.0 | At once | 29.905 s | 30.067 s | 36.307 s | 38.574 s |
| 0.3.0 | After 40 s | 0.242 s | 0.201 s | 46.742 s | 46.266 s |
| 0.3.1 | At once | 29.911 s | 30.078 s | 37.077 s | 39.545 s |
| 0.3.1 | After 40 s | 0.289 s | 0.269 s | 46.424 s | 46.652 s |

The test used the published Linux commands, a generated 16 MiB file and an isolated loopback network in Ubuntu on WSL 2. The link allowed 20 Mbit/s with a 50 ms round trip and no configured loss. Each row covers one send and one fetch. Only the initiating process was killed. The immediate retries resumed at 4,210,688 bytes. Every retry saved one file with the original SHA-256. This test used no phone.

A live process can also go quiet. With a 200 ms round trip and 0.2% configured loss, pausing the initiator for seven seconds and then resuming it worked both ways on both releases. A second command using the same home during the pause returned `busy` in 6 to 10 ms. That tests the local lock. Two independent apps do not share it.

[Issue #326](https://github.com/Today20092/peerdrop/issues/326), since [fixed](#a-retry-right-after-a-kill), asked for acceptance within five seconds. Silence for five seconds alone would have cut off the live process. The Rust peer waits up to [40 seconds](../../crates/peerdrop/src/serve.rs) to take the turn and can then decline with `busy`. That limit does not guarantee acceptance.

## Simulated slower networks

Both programs in one container on the Ubuntu PC, with `tc netem` on loopback. The delay is for the round trip. Three samples of each:

| Input | 100 Mbit/s, 40 ms, no loss: `send` | `fetch` | 50 Mbit/s, 80 ms, 0.1% loss: `send` | `fetch` |
| --- | ---: | ---: | ---: | ---: |
| 1 file of 1 GiB | 101.8 s | 101.5 s | | |
| 10,000 files of 1 KiB | 8.0 s | 8.3 s | 15.9 s | 16.2 s |
| 64 files of 8 MiB | 50.0 s | 50.1 s | | |
| 2,000 files of 128 KiB | 24.7 s | 24.8 s | 48.9 s | 49.3 s |
| 25,000 empty folders | | | 6.4 s | 5.8 s |
| Two at once: 64 × 8 MiB | 74.1 s | 74.2 s | | |
| Two at once: 2,000 × 128 KiB | 50.7 s | 51.8 s | | |

All samples passed. The line is the limit in each, not the QUIC windows. [One large file over a long way](long-distance.md) measures the windows and the number of streams at 100 and 200 ms.

## A retry right after a kill

A retry no longer waits for the old connection to time out ([#326](https://github.com/Today20092/peerdrop/issues/326)). Measured on 30 December 2026 with a 16 MiB file: the program that sent or fetched was killed after 4 MiB, and `peerdrop retry` started at once. Both programs in one container on the Ubuntu PC, with `tc netem` on loopback at 20 Mbit/s. Two samples of each, from the start of the retry:

| Network | Direction | 0.3.1: accepted | 0.3.1: file saved | After #353: accepted | After #353: file saved |
| --- | --- | ---: | ---: | ---: | ---: |
| 50 ms, no loss | `send` | 30.1, 30.1 s | 36.3, 36.2 s | 4.3, 4.5 s | 10.5, 10.6 s |
| 50 ms, no loss | `fetch` | 30.1, 30.1 s | 36.6, 36.6 s | 4.3, 4.4 s | 11.3, 14.3 s |
| 200 ms, 1% loss | `send` | 31.1, 31.3 s | 38.7, 38.7 s | 5.4, 5.8 s | 14.2, 13.4 s |
| 200 ms, 1% loss | `fetch` | 30.7, 30.8 s | 67.6, 67.2 s | 9.4, 11.6 s | 66.7, 47.7 s |

Every retry went on from what had arrived, and saved one file with the right SHA-256. The other side waits for 4 s of silence, or 8 round trips if that is longer, so a slow link takes longer. A sender and a fetching program that were stopped for 7 s and then went on (200 ms, 0.2% loss) both finished. **Not tested with a phone.**

**On the lossy link a `fetch` that goes on is slow, with 0.3.1 too.** After it was accepted it needed about 36 to 57 s, where the whole file without a kill took 12 to 13 s (four samples, 0.3.1). There the shorter wait does not show that the file is saved sooner. With a queue of 100,000 packets on the same link, four more samples took 39 to 71 s with 0.3.1 and 49 to 71 s after #353.

## Relay on the LAN

`peerdrop relay run` without limits on the Ubuntu PC. Both peers ran on the Windows PC, so its Wi-Fi carried every byte up and down again. One stream, not a saved file ([`web relay-speed`](relay.md)):

| Size | Through the relay on the LAN | Through a relay on the same PC |
| --- | --- | --- |
| 64 MiB | 24.4, 31.8, 29.5, 28.3, 15.3 MB/s | 25.7, 23.9 MB/s |
| 256 MiB | 15.1, 17.5, 17.0 MB/s | 22.9 MB/s |
| 1 GiB | 10.8, 11.7 MB/s | 22.7 MB/s |

Longer runs were slower on the LAN and not on one PC, so the relay program itself is not the likely cause. Which part of the way slows down is not known. Relays at a distance are in [How fast is a relay?](relay.md).

## IPv6 and an IPv4 receiver

On 28 December 2026 we tested [#299](https://github.com/Today20092/peerdrop/issues/299)
in three Linux network namespaces on one computer. Only the middle one could
reach both networks. [TAYGA](https://manpages.debian.org/testing/tayga-core/tayga.8.en.html)
0.9.2 translated between IPv6 and IPv4. The sender could reach the receiver
through the gateway's IPv6 prefix but had no IPv4 route of its own.
No public service or mobile network took part.

The Linux command from 0.2.0 sent 1,048,579 generated bytes with `--local`
and one attempt. Every successful transfer returned a saved receipt and
matched the original file. Each link allowed one use.

| Sender and link | IPv4 receiver | Result |
| --- | --- | --- |
| IPv4 control from the gateway | 0.2.0 | Direct, arrived |
| IPv6 only, link with an IPv4 address | 0.2.0 | Timed out in 45 s, exit 6. No file arrived |
| IPv6 only, link with the gateway's IPv6 address for the receiver | [Python peer at 8ed5309](https://github.com/Today20092/peerdrop/tree/8ed5309dbdabdcdf2441c349812dd7f7e1bba356/interop/python/peerdrop_py) | Direct v2 through NAT64, arrived |
| IPv4 link with client-side translation as well (464XLAT) | 0.2.0 | Direct, arrived |

The Python peer issued the grant for its own inbox. It advertised its UDP
port with the receiver's IPv4 address embedded in the test network's
`2001:db8:64::/96` prefix. The sender reported that IPv6 destination.
An IPv4 address alone gave the sender no way to learn this prefix.
The command did not discover or synthesize it.

For a separate check between two IPv6 peers, run
[`bash scripts/ipv6-only.sh target/debug/peerdrop`](../../scripts/ipv6-only.sh)
on a disposable Linux runner that allows network namespaces. It tests
`local_only` and `direct_only` before and after restarting the receiver with
HTTP proxies in the environment. It requires an IPv6 direct path, identical
file contents and zero TCP connection attempts on both peers.

## Repeat it

Both computers need Python 3.11 and the same build of the command. The other one is reached with `ssh`:

```sh
python scripts/real_network.py HOST --here peerdrop.exe --there bin/peerdrop --work DIR --runs 3 > lan.csv
python scripts/real_network.py HOST --here peerdrop.exe --there bin/peerdrop --work DIR --large 50
```

`-` in place of `HOST` runs both sides on this computer, which is how the simulated networks were measured, inside a container with `tc qdisc add dev lo root netem rate 100mbit delay 20ms`.

To repeat the run on a phone, see [the field app](../../scripts/android/field/README.md).

## Not measured

- A `fetch` that is cut on a phone, and any phone run on the release candidate. Repeated samples and other mobile networks. Two computers in two homes are in [long-distance.md](long-distance.md#two-homes-with-and-without-the-vpn), without the inputs above.
- The same runs on an idle PC against Waft's main version.
- `lan` and `wan` in [`perf-tolerance.json`](perf-tolerance.json), which come from another benchmark.
