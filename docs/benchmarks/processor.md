# Where a local transfer spends CPU time

**Tune the existing receiver first.** Scheduling and synchronization accounted for
48% of its sampled CPU time with 1,000 files. For a single file the sender's
largest cost was putting packets on the socket. The measurements below give
targets for experiments. They do not measure the gain from any change.

On 28 December 2026 the command sent a generated 1 GiB file and then a folder
of 1,000 files of 3 MiB each. Each transfer used a fresh sender and receiver,
private temporary homes, one attempt, `local_only` and a direct path. Both the
saved receipt and a SHA-256 digest covering every path and every file had to
match. These runs were on **one computer**. A two-computer LAN CPU profile is
still missing. See the separate [LAN transfer measurements](real-network.md).

## Linux CPU samples

Ubuntu 26.04 on WSL 2, kernel 6.18.58.1, x86-64. Rust 1.101.0, release with
line tables, [d02373a](https://github.com/Today20092/peerdrop/tree/d02373a0b5f6dda9c440d33c4cae32223349e3f0).
GNU gprofng sampled each process at 1 ms for one run of each workload.
Each column shows percentages of
that process's CPU samples. The last column pools all 28,408 ms, so the longer
folder run weighs more. Percentages are rounded separately.

| Cost | File send | File receive | Folder send | Folder receive | Pooled |
| --- | ---: | ---: | ---: | ---: | ---: |
| Async runtime, wakeups and locks | 21.2 | 33.1 | 21.3 | 48.1 | 36.5 |
| UDP send and receive system calls | 31.7 | 11.0 | 27.9 | 7.7 | 15.9 |
| File reads, writes and syncs | 6.6 | 15.1 | 9.8 | 13.8 | 12.2 |
| Rest of QUIC | 14.7 | 13.3 | 16.6 | 8.8 | 12.0 |
| Other and unresolved | 12.6 | 12.2 | 9.9 | 12.1 | 11.5 |
| Clock reads | 5.7 | 7.8 | 6.4 | 4.8 | 5.7 |
| Packet encryption and decryption | 4.9 | 3.9 | 4.9 | 2.3 | 3.4 |
| BLAKE3 and Bao | 2.2 | 3.0 | 2.6 | 1.8 | 2.2 |
| Copies and allocation | 0.3 | 0.6 | 0.6 | 0.5 | 0.5 |
| **Sampled CPU, ms** | **2,443** | **3,111** | **8,094** | **14,760** | **28,408** |

The script subtracts child time before counting a frame. It uses the closest
named caller for an unresolved leaf and resolves static program addresses
with `addr2line`. The first recognized name in a symbol takes precedence over
later type arguments. A plain read or write counts as a wakeup only when its
caller is in Mio or a waker. Generic system calls with a runtime caller
count as runtime work. Other generic calls stay in “Other”.
Inlined code and unnamed library routines can hide small copies or arithmetic.
File calls include metadata writes by the command. A CPU sample cannot tell us
how long a disk or peer took to respond.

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

In a separate run Very Sleepy 0.91 collected stacks for the two processes. Its
elapsed-time samples include parked threads. They cannot supply the Linux
table's CPU percentages. A Windows CPU-only stack profile is still missing.
Compare costs within each run. The profilers add different overheads.

## Did UDP batching happen?

In a separate 64 MiB check, both systems sent several packets in one call.
Neither showed a receive containing several segments in that check.

- On Linux, `strace -f -s 0 -e trace=setsockopt,sendmsg,sendmmsg,recvmsg,recvmmsg`
  on the two processes showed 15,371 sender messages carrying UDP segmentation
  metadata (GSO). The receive socket enabled GRO. The receiver made 9,738
  `recvmmsg` calls and showed no UDP GRO control message. Reading multiple
  datagrams in one call does not prove the kernel combined them.
- On Windows a test-only build of `noq-udp` 1.7.0 counted whether any successful
  `WSASendMsg` had an effective segment size and whether any receive had a
  nonzero stride smaller than its length. Both peers saw the first condition,
  neither saw the second. The probes emitted only a flag per condition. No
  change to the transport is part of the profiling script.

## What to try

The estimates below assume a 10% cut to one cost with all other work unchanged.
They describe pooled CPU savings. Transfer time may stay the same.

| Cost | Next experiment | Estimated total CPU saved | Wire change |
| --- | --- | ---: | --- |
| Scheduling | Group ready writes per file before waking the blocking pool, preserving durability boundaries | 3.7% | No |
| UDP calls | Compare packets per successful send and receive across batch sizes at fixed throughput | 1.6% | No |
| File operations | Compare larger sequential writes with the same sync points and saved receipts | 1.2% | No |

[Direct QUIC and TLS/TCP](../protocol/extensions/lan-bindings.md) give different
comparisons for [#165](https://github.com/Today20092/peerdrop/issues/165).
Direct QUIC keeps packet processing. TLS/TCP replaces the QUIC and UDP paths
with stream processing and TLS. Neither removes file verification or the work
of waking a writer. The [Tailcat trial](https://github.com/Today20092/peerdrop/tree/f973b4f2e822ed5f1e0be02d5a2cb6cc1f851479/experiments/tailcat)
in [#97](https://github.com/Today20092/peerdrop/issues/97) replaces the transport
with a pipe and an external program. A fair comparison must charge that program
for its CPU too and keep the same receipt and integrity checks.

## Reproduce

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
