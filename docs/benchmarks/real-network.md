# Two computers on a real network

Measured on 27 December 2026 for [#34](https://github.com/Today20092/peerdrop/issues/34), with the `peerdrop` command on both sides. The samples are in [the CSV](real-network-2026-12-27.csv).

**What is real here and what is not.** The LAN and relay results crossed a home network between two computers. The two slower networks are simulated on one computer. No direct connection over the internet has been measured yet.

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

## Relay on the LAN

`peerdrop relay run` without limits on the Ubuntu PC. Both peers ran on the Windows PC, so its Wi-Fi carried every byte up and down again. One stream, not a saved file ([`web relay-speed`](relay.md)):

| Size | Through the relay on the LAN | Through a relay on the same PC |
| --- | --- | --- |
| 64 MiB | 24.4, 31.8, 29.5, 28.3, 15.3 MB/s | 25.7, 23.9 MB/s |
| 256 MiB | 15.1, 17.5, 17.0 MB/s | 22.9 MB/s |
| 1 GiB | 10.8, 11.7 MB/s | 22.7 MB/s |

Longer runs were slower on the LAN and not on one PC, so the relay program itself is not the likely cause. Which part of the way slows down is not known. Relays at a distance are in [How fast is a relay?](relay.md).

## Repeat it

Both computers need Python 3.11 and the same build of the command. The other one is reached with `ssh`:

```sh
python scripts/real_network.py HOST --here peerdrop.exe --there bin/peerdrop --work DIR --runs 3 > lan.csv
python scripts/real_network.py HOST --here peerdrop.exe --there bin/peerdrop --work DIR --large 50
```

`-` in place of `HOST` runs both sides on this computer, which is how the simulated networks were measured, inside a container with `tc qdisc add dev lo root netem rate 100mbit delay 20ms`.

For a phone on mobile data, see [the field app](../../scripts/android/field/README.md).

## Not measured

- A direct connection over the internet, and a phone. The field app passes all its steps on an emulator, which is not a real network.
- The same runs on an idle PC against Waft's main version.
- `lan` and `wan` in [`perf-tolerance.json`](perf-tolerance.json), which come from another benchmark.
