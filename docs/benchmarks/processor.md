# Where a local transfer spends CPU time

**Count blocking tasks per chunk on the existing receiver first.** On Linux under WSL 2,
22% of the folder receiver's samples were in system calls directly under
blocking task submission. UDP calls took 7.7% on that receiver and were the
largest single-file sender cost. On Windows the kernel accounted for 71–72%
of the two processes' combined CPU time. We need Windows stacks to find out
which calls cost the most there.

On 28 December 2026 the command sent a generated 1 GiB file and then a folder
of 1,000 files of 3 MiB each. Each transfer used a fresh sender and receiver,
private temporary homes, one attempt, `local_only` and a direct path. Both the
saved receipt and a SHA-256 digest covering every path and every file had to
match. The first two tables cover one computer. A [separate LAN run](#two-computers-on-a-lan)
uses a Windows sender and an Ubuntu receiver.

### Time for each workload

The [numbers from these runs](processor-2026-12-28.json) cover one pass per
system, large file first. Elapsed time runs from starting the sender until both
commands exit. CPU time adds the sender and receiver. A GiB is 1,024 MiB.

| System | Input | Elapsed | CPU time | CPU seconds per GiB |
| --- | --- | ---: | ---: | ---: |
| Linux, WSL 2, sampled | 1 GiB | 10.967 s | 5.554 s | 5.55 |
| Linux, WSL 2, sampled | 3,000 MiB | 50.162 s | 22.854 s | 7.80 |
| Windows | 1 GiB | 9.463 s | 27.264 s | 27.26 |
| Windows | 3,000 MiB | 45.966 s | 115.529 s | 39.43 |

The Windows totals were 4.9 and 5.1 times the Linux samples. The runs use
different CPU accounting, profiling overhead and filesystems. Cache state,
background activity and power settings were uncontrolled. These ratios
describe the runs only.

## Linux CPU samples

Ubuntu 26.04 on WSL 2, kernel 6.18.58.1, x86-64. Rust 1.101.0, release with
line tables, [d02373a](https://github.com/Today20092/peerdrop/tree/d02373a0b5f6dda9c440d33c4cae32223349e3f0).
GNU gprofng sampled each process at 1 ms for one run of each workload.
Each column shows percentages of
that process's CPU samples. The last column pools all 28,408 ms, so the longer
folder run weighs more. Percentages are rounded separately. Treat the rows
near 11% as tied. One run cannot establish their order.

| Cost | File send | File receive | Folder send | Folder receive | Pooled |
| --- | ---: | ---: | ---: | ---: | ---: |
| Async runtime, wakeups and locks | 24.5 | 35.7 | 23.3 | 49.2 | 38.2 |
| UDP send and receive system calls | 31.7 | 11.0 | 27.9 | 7.7 | 15.9 |
| Rest of QUIC | 14.7 | 13.3 | 16.6 | 8.8 | 12.0 |
| Other and unresolved | 12.6 | 12.2 | 9.9 | 12.1 | 11.5 |
| File reads, writes and syncs | 3.4 | 12.4 | 7.8 | 12.8 | 10.5 |
| Clock reads | 5.7 | 7.8 | 6.4 | 4.8 | 5.7 |
| Packet encryption and decryption | 4.9 | 3.9 | 4.9 | 2.3 | 3.4 |
| BLAKE3 and Bao | 2.2 | 3.0 | 2.6 | 1.8 | 2.2 |
| User-space copies and allocation | 0.3 | 0.6 | 0.6 | 0.5 | 0.5 |
| **Sampled CPU, ms** | **2,443** | **3,111** | **8,094** | **14,760** | **28,408** |

The script subtracts child time before counting a frame. It uses the closest
named caller for an unresolved leaf and resolves static program addresses
with `addr2line`. The first recognized name in a symbol takes precedence over
later type arguments. The script follows a read or write through the standard
library's file wrapper to identify Mio wakeups. Recounting the original samples
moved 485 ms of writes to the event counter from file I/O to runtime work
across both ends of both transfers. The JSON's `wsl2_runtime_ms` breaks down
the runtime row without adding to the totals.

Of 7,264 ms in the folder receiver's runtime group, 5,829 had a generic
`syscall` under a runtime or synchronization caller. In 3,290 of those the
immediate caller was the blocking pool's `spawn_task`. The same rule counted
227 ms on the single-file receiver. The rest of the folder receiver's runtime group included 329 ms in
`epoll_wait`, 305 ms in named futex functions, 159 ms in wakeup writes and
642 ms in other runtime code. A generic call doesn't identify the kernel
operation. Calls without a recognized runtime caller stay in “Other”.

Inlined application code can appear under a task poll. Copies inside the kernel
count toward the calling operation. File calls include metadata writes by the
command. The guest clock can affect the cost of reading time. CPU samples
cannot tell us how long a disk or peer took to respond.

## Windows CPU totals

Windows 11 x86-64, Rust 1.101.0, release with line tables,
[bf836a2](https://github.com/Today20092/peerdrop/tree/bf836a2532eebaf8eac7abdc783b1fcd9b8e4414).
The Rust sources and lockfile match the Linux build. The table uses
`GetProcessTimes` after each process exited, in milliseconds. Each row is one
run with no stack profiler attached.

| Workload | Sender user | Sender kernel | Receiver user | Receiver kernel |
| --- | ---: | ---: | ---: | ---: |
| One file | 3,484 | 7,734 | 4,343 | 11,703 |
| Folder | 13,218 | 27,000 | 19,515 | 55,796 |

The kernel shares were 71.3% for the file and 71.7% for the folder.

In a separate run Very Sleepy 0.91 collected stacks for the two processes. Its
elapsed-time samples include parked threads. They cannot supply the Linux
table's CPU percentages. A Windows CPU-only stack profile is still missing.
Compare costs within each run. The profilers add different overheads.

## Two computers on a LAN

The same Windows build sent each workload once over Wi-Fi to a wired
Ubuntu desktop with a Core i5-4460. The receiver ran the Linux build above.
Both used `local_only` and a fresh home. The sender reported a direct v2 path
and a saved receipt for every file. The digests of the paths and contents
matched. Other tests ran on the Windows PC during these samples.

| Input | Sender elapsed | Windows user CPU | Windows kernel CPU | Ubuntu sampled CPU |
| --- | ---: | ---: | ---: | ---: |
| 1 GiB | 26.533 s | 6.671 s | 15.640 s | 15.692 s |
| 1,000 files of 3 MiB | 63.901 s | 18.062 s | 43.171 s | 44.552 s |

The receiver spent 15.3% of the file samples and 25.4% of the folder samples
in the runtime. Other or unresolved samples accounted for 30.2% and 25.8%.
The [raw counts](processor-2026-12-28.json) under `lan` stay separate from
the WSL estimates. The CPU, filesystem and network all changed.

To repeat this trial, use the same inputs and build flags below. Start
`serve --once --route-policy local_only` under `gprofng collect app -p 1`
on the receiver. Create a one-use link for a new folder, copy the file
privately and send from Windows with `--attempts 1 --route-policy local_only`.
Measure only the sender process with `GetProcessTimes`. The sender clock
stops at process exit. The separate finish signal in the JSON includes the
time for the receiver to exit and report over SSH. Compare the digests after
both commands finish. The [network benchmark](real-network.md) describes
the two machines.

## Did UDP batching happen?

In a separate 64 MiB check, both systems sent several packets in one call.
Neither showed a receive containing several segments in that check.

- On Linux, `strace -f -s 0 -e trace=setsockopt,sendmsg,sendmmsg,recvmsg,recvmmsg`
  on the two processes counted 15,371 occurrences of the segmentation control
  type (GSO) in the sender trace. The receive socket enabled GRO. The counter
  saw 9,738 `recvmmsg` calls and no UDP GRO control type on the receiver.
  Only the counts were retained. Neither the fraction of successful batched
  sends nor the absence of GRO on other receives follows from these counts.
- On Windows a test-only build of `noq-udp` 1.7.0 counted whether any successful
  `WSASendMsg` had an effective segment size and whether any receive had a
  nonzero stride smaller than its length. Both peers saw the first condition,
  neither saw the second. The probes emitted only a flag per condition. No
  change to the transport is part of the profiling script. The instrumented
  build was a one-off and is unavailable for replay.

## What to try

The estimates below assume a 10% cut to one cost with all other work unchanged.
They describe pooled WSL 2 CPU savings. Transfer time may stay the same.
The [folder writer](../../crates/peerdrop/src/folder.rs) submits a blocking
task for each chunk. Generic calls under `spawn_task` on the two receivers
accounted for 3,517 ms, or 12.4% of all samples. The share attributable to
writes alone is unknown. Count submissions before deciding whether to group
writes. That experiment is local to the receiver. UDP batching has the larger
pooled estimate but also depends on the operating system and network.

| Cost | Next experiment | Estimated total CPU saved | Wire change |
| --- | --- | ---: | --- |
| Blocking task submission on the receivers | Group ready writes per file before waking the blocking pool, preserving durability boundaries | 1.2% | No |
| UDP calls | Compare packets per successful send and receive across batch sizes at fixed throughput | 1.6% | No |
| QUIC | Compare CPU per delivered byte with the opt-in direct QUIC binding on the same path | 1.2% | No |
| File operations | Compare larger sequential writes with the same sync points and saved receipts | 1.0% | No |

[Direct QUIC and TLS/TCP](../protocol/extensions/lan-bindings.md) give different
comparisons for [#165](https://github.com/Today20092/peerdrop/issues/165).
Direct QUIC keeps packet processing. TLS/TCP replaces the QUIC and UDP paths
with stream processing and TLS. Neither removes file verification or the work
of waking a writer. The [Tailcat trial](https://github.com/Today20092/peerdrop/tree/f973b4f2e822ed5f1e0be02d5a2cb6cc1f851479/experiments/tailcat)
in [#97](https://github.com/Today20092/peerdrop/issues/97) replaces the transport
with a pipe and an external program. A fair comparison must charge that program
for its CPU too and keep the same receipt and integrity checks.

## Reproduce

The command below profiles two local processes. Separate one-off scripts
produced the runtime breakdown and the LAN rows. The repository includes
the measurements and method for both. The JSON records the SHA-256 of
each LAN executable and of both shared measurement scripts as they were at
[d835a5f](https://github.com/Today20092/peerdrop/tree/d835a5f81d6ed11bc0404e1bb9b0a8de7c9b1cc2). The Ubuntu
receiver's binary matched the one used in WSL, including its line tables.

Build the command first with `CARGO_PROFILE_RELEASE_DEBUG=line-tables-only`
in the environment and `cargo build --locked --release -p peerdrop-cli`.
Keep the Windows PDB alongside the executable. Reserve more than 6 GiB of
free disk for the generated folder and its copy, plus room for the profiles.
Use a new private output directory. Adjust the binary path if Cargo builds
elsewhere.

On Linux install GNU gprofng and addr2line, then run

```sh
uv run --frozen --project interop/python python scripts/profile_transfer.py --peer target/release/peerdrop --out ../cpu-linux
```

On Windows measure process CPU time directly.

```powershell
uv run --frozen --project interop/python python scripts/profile_transfer.py --peer target/release/peerdrop.exe --out ../cpu-windows
```

To collect wall-clock stacks separately, give a fresh output directory and
append `--sleepy C:/Tools/VerySleepy/sleepy.exe` with the installed path to
[Very Sleepy](https://github.com/VerySleepy/verysleepy/wiki/Command-Line-Usage).
Append `--smoke` to test the setup with 64 MiB. The two full workloads each
print one JSON record. The raw profiles can contain local paths and command
arguments. Keep them private. Only share the numeric summaries.
