# Where a local transfer spends CPU time

**Count blocking tasks per chunk on the existing receiver first.** On Linux under WSL 2,
22% of the folder receiver's samples were in system calls directly under
blocking task submission. Runtime work as a whole accounted for 49.2% of that
receiver's samples. On the Ubuntu desktop receiving the same folder over the
LAN, the runtime share was 25.4%. The hardware, filesystem and network differed.
UDP calls took 7.7% on the WSL 2 folder receiver and were the largest
single-file sender cost. In a separate Windows guest the
runtime was also the largest named cost overall, at 23.9%. UDP calls
took 15.8%, other named work took 14.8% and file operations took 13.3%.

On 28 December 2026 the command sent a generated 1 GiB file and then a folder
of 1,000 files of 3 MiB each. Each transfer used a fresh sender and receiver,
private temporary homes, one attempt, `local_only` and a direct path. Both the
saved receipt and a SHA-256 digest covering every path and every file had to
match. The first two tables cover one computer. A [separate LAN run](#two-computers-on-a-lan)
uses a Windows sender and an Ubuntu receiver.

### Time for each workload

The [numbers from these runs](processor-2026-12-28.json) cover one pass per
system, large file first. Elapsed time runs from starting the sender until both
commands exit. Each CPU figure adds the sender and receiver. A GiB is 1,024 MiB.

| System | Input | Elapsed | CPU measure | Seconds | Seconds per GiB |
| --- | --- | ---: | --- | ---: | ---: |
| Linux, WSL 2 | 1 GiB | 10.967 s | Profiler samples | 5.554 | 5.55 |
| Linux, WSL 2 | 3,000 MiB | 50.162 s | Profiler samples | 22.854 | 7.80 |
| Windows | 1 GiB | 9.463 s | Process total | 27.264 | 27.26 |
| Windows | 3,000 MiB | 45.966 s | Process total | 115.529 | 39.43 |

Windows counted user and kernel time for both processes. On Linux, `gprofng`
estimated time from the samples it collected. We did not record the Linux
process totals separately, so we cannot say how much CPU time the profiler
missed or compare CPU costs across systems. Use the samples to find where
time went within each run. Profiling overhead and filesystems differed.
Cache state, background activity and power settings were uncontrolled.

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
table's CPU percentages.

## Windows CPU samples

On 29 December a separate release build (`d835a5f8` on the profiling
branch, Rust 1.101.0 with line tables) ran in an offline Windows Sandbox.
The Rust source and lockfile match the build above. Windows Performance
Recorder sampled the running threads of the sender and receiver.
The [repeat run](processor-windows-2026-12-29-repeat.json) used the
[reader in this repository](../../scripts/windows_samples.py). It took
11.579 s for the file and 57.393 s for the folder. Both receivers verified
every file. Other tests ran on the host. Compare costs within this run.

| Cost | File send | File receive | Folder send | Folder receive | Pooled |
| --- | ---: | ---: | ---: | ---: | ---: |
| Async runtime, wakeups and locks | 20.1 | 23.0 | 21.7 | 25.6 | 23.9 |
| UDP send and receive calls | 26.9 | 14.1 | 24.6 | 10.6 | 15.8 |
| Other named work | 5.4 | 16.8 | 6.2 | 19.6 | 14.8 |
| File reads, writes and syncs | 6.5 | 12.0 | 7.1 | 17.3 | 13.3 |
| Rest of QUIC | 16.3 | 11.9 | 15.7 | 8.3 | 11.2 |
| User-space copies and allocation | 10.6 | 9.1 | 12.1 | 8.0 | 9.4 |
| Clock reads | 3.3 | 4.6 | 3.8 | 2.9 | 3.3 |
| Packet encryption and decryption | 5.2 | 3.5 | 4.3 | 2.1 | 3.0 |
| Unattributed | 2.5 | 2.5 | 2.0 | 3.8 | 3.1 |
| BLAKE3 and Bao | 3.2 | 2.5 | 2.4 | 1.8 | 2.1 |
| **Samples** | **14,751** | **22,027** | **54,709** | **118,162** | **209,649** |

Each percentage is a share of samples. The longer folder run has more
weight in the pooled column. For each process the sample count was within
7% of its CPU time in milliseconds. The trace lost no events or buffers.
In 474 samples the stack was missing. In another 1,606 the first frame
differed from the sampled instruction. The reader put the sampled
instruction first in both cases.

The [first capture](processor-windows-2026-12-29.json) used the same
executable and inputs. It counted 171,510 samples across both runs. The
file took 9.858 s and the folder took 46.735 s. Runtime work accounted
for 24.8%, UDP 15.8%, other named work 15.0% and file operations 13.0%.
That record does not establish which reader produced it. Keep those
figures separate.

In the repeat, samples fell in 23 matched images. The reader could not
match one of the 25 supplied images to the trace. The public counts do
not identify it. If the stack contains an unmatched frame, the reader
may attribute its work to another frame.

A kernel copy
under a UDP or file operation belongs to that operation. A user-space
`memcpy` counts as a copy. Other named work includes file-system metadata
checks such as free-space queries. Unattributed samples have no matching
operation or named application frame. Inlining and the different Windows
and Linux kernel interfaces limit comparisons between rows.
On loopback a send can also do some of the local receive work. The
sender and receiver columns therefore do not predict the split on a LAN.

Other named work combines unrelated calls. Separate file creation, free-space
queries and renames in a fresh private trace on both systems. The public
counts omit frame names, so they cannot give those separate shares.

On Windows, reducing each of the following costs by 10% in isolation
would have these effects on total sampled CPU. None requires a wire change.

| Cost | Experiment | Estimated CPU saved |
| --- | --- | ---: |
| Runtime | Count wakeups per chunk and group ready writes for each file | 2.4% |
| UDP | Compare calls per delivered byte across batch sizes | 1.6% |
| Other named work | Count free-space queries and test sharing a query within a reservation if the same space limits hold | 1.5% |
| File operations | Combine adjacent writes while preserving the same sync points | 1.3% |

Start with the existing receiver on both systems. Changing the transport
alone leaves the folder writer in place. The Windows runtime group
includes more than writing, so the first estimate is for the whole
group. Likewise, 1.5% assumes a cut across other named work. Neither
estimate predicts how much changing one function will save.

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

### Reproduce the Windows CPU table

Use a disposable, offline x86-64 Windows VM with the Windows Performance
Toolkit and LLVM on `PATH`. Run the capture from an elevated PowerShell
session inside that VM. Recording is system-wide. Keep unrelated apps and
data out of the VM. Use a short `--smoke` run before measuring both inputs.
Start with fresh output paths for each capture.

Prepare a private directory `../symbols` containing the measured
`peerdrop.exe` with its PDB, and local copies of the matching Windows
images and PDBs. Fetch the matching Windows PDBs from the Microsoft
symbol server on a connected machine first, then copy them in. Use the
files for the VM's build. Suggested inputs include
`ntoskrnl.exe`, `ntfs.sys`, `fltmgr.sys`, `afd.sys`, `tcpip.sys`,
`netio.sys`, `ndis.sys`, `wdf01000.sys` and the DLLs for Ntdll, Kernel32,
KernelBase, UCRTBase, MSVCRT, VCRuntime140, WS2_32, MSWSock, Win32u,
Advapi32, Bcrypt, BcryptPrimitives, Rpcrt4 and Sechost. Missing images
can change the shares. Use the same set for comparisons.

```powershell
wpr -start scripts/cpu.wprp!PeerCPU -filemode
if ($LASTEXITCODE) { throw 'Could not start recording' }
try {
  uv run --frozen --offline --project interop/python python scripts/profile_transfer.py --peer target/release/peerdrop.exe --out ../cpu-samples
  if ($LASTEXITCODE) { throw 'Transfer failed' }
} finally {
  wpr -stop ../cpu.etl
  if ($LASTEXITCODE) { throw 'Could not save trace' }
}
uv run --frozen --offline --project interop/python python scripts/windows_samples.py --profiles ../cpu-samples --trace ../cpu.etl --symbols ../symbols
```

The reader uses Xperf's English output and LLVM's `llvm-readobj`,
`llvm-pdbutil` and `llvm-symbolizer`. It matches the PDB identifier and
age, checks for lost events and reused process IDs, then counts each
sample once. `matched_images` counts images used by samples.
`missing.unmatched_images`, when present, counts supplied images the
reader could not match in the trace. Check those pairs before comparing
runs. Record the source revision, Rust version, number of supplied images
and SHA-256 digests of the executable, PDB and reader. Keep the private
`processes.json` files, trace, binaries and symbols in the VM. Save the
numeric report and build identifiers before discarding it.
