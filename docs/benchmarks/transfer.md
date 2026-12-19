# Compare two senders with one receiver

For [#34](https://github.com/Today20092/peerdrop/issues/34), use two packaged CLI builds and hold the receiver fixed. Run from a private directory with CPython 3.12 or later. Each process uses a fresh PeerDrop home. The runner creates synthetic files in the working directory and removes its own temporary directories on normal exit. It reserves 30 GiB plus 10% above the estimated payload storage. A local run needs space for both copies.

## Check the setup

```sh
python3 scripts/bench_transfer.py --base ./old/peerdrop --candidate ./new/peerdrop --receiver ./new/peerdrop --out smoke.json
```

On the Dell, prefix the command with `dell-job run`. Give each run a new output filename. The default sends three 1 KiB files twice and checks every byte after receipt. A successful smoke run exits zero without issuing a performance verdict.

## Use another machine

For a short Windows test without SSH, use the [portable receiver](../../scripts/portable/README.md). It verifies one 1 MiB file and one 100 MiB file with a paired sender. Run this separately from the five-pair comparison.

With the owner's permission, use a dedicated ordinary account with key-based OpenSSH and SFTP. Confirm its host key independently and configure an SSH alias on the sender. The runner uses batch mode and strict host key checking. Both SSH and SFTP must start in the same private home directory. Copy the three scripts `bench_transfer.py`, `bench_data.py`, `bench_report.py` and the fixed receiver executable into `peerdrop-bench` under that home. Use the same CPython version at each end. Give the receiver account write access to its own home and enough disk space. No administrator account is needed.

```sh
python3 scripts/bench_transfer.py --base ./old/peerdrop --candidate ./new/peerdrop --host benchpc --remote-python python --remote-binary peerdrop.exe --policy direct_only --out remote-smoke.json
```

The defaults for a Unix receiver are `python3` and `peerdrop`. SSH starts the receiver and SCP copies a one-use, byte-limited grant into a private temporary directory. Only PeerDrop reads the grant. PeerDrop sends the payload independently of SSH. Keep the default `local_only` on a physical LAN. Use `direct_only` for other direct paths. A direct PeerDrop socket can still cross a VPN. Verify the underlying network separately before labeling a run WAN, LAN or VPN. Record the revision, machine specifications, physical route and any network shaping alongside the JSON. Never publish a grant, raw CLI output or address.

## Run a comparison

Append `--case medium --pairs 5` to either command with a fresh output name. Runs alternate base first and candidate first. Each case sends a directory. The single-file cases are tiny (1 KiB), medium (1 MiB), bulk (100 MiB), gib (1 GiB) and large (50 billion bytes). The many case sends 10,000 files of 1 KiB. Planned payloads over 1 GiB require `--allow-large`. Five large pairs move 500 GB before overhead. Check data caps and the one-hour per-send timeout first. The Dell's one-hour limit covers the entire job.

The timer covers sender startup through CLI exit including the receipt. Generation, receiver startup and independent verification are excluded. A failure stops the run. The report keeps per-run timings, binary hashes, OS, route class, failure stage and medians. A noisy base or an incomplete comparison exits nonzero. Repeat a regression with a second set under the [release controls](release-verification.md).

This measures cold end-to-end delivery. Use the [disk and wire controls](many.md), [metadata benchmarks](paging.md), [recovery tests](recovery.md) and [QUIC experiments](windows.md) separately. Peak memory, concurrent sends, interrupted transfers, physical route verification and forced relay runs still need separate evidence.

## Dell Linux trial, 18 December 2026

The sender builds were the x86-64 Ubuntu package artifacts from [5b0395f](https://github.com/Today20092/peerdrop/commit/5b0395fdb448234346b07937d7931e2b9888184d) and [9ae4406](https://github.com/Today20092/peerdrop/commit/9ae4406cad059758eeb507b16d508ab75ca4c2d2). The receiver stayed on the latter. Both archive checksums matched. On one machine with `local_only`, all five [medium pairs](transfer/medium.json) and one [bulk pair](transfer/bulk.json) arrived with the expected bytes. These are runner checks only. Repeat with the chosen release base and candidate on separate machines.

The first 10,000-file run stopped at 999 saved files with a soft open-file limit of 1,024. The receiver exited and the sender had to be stopped. Raising the soft limit to 32,768 for the job alone let both senders deliver all 10,000 files. The [low-limit repeat](transfer/many-1024.json) failed again and the runner stopped automatically. The [higher-limit samples](transfer/many-32768.json) are a separate control. Reproduce it before claiming support for large trees on default Linux limits. The receiver has since been given a [limit on files in flight](many.md#open-files-on-linux-18-december-2026), measured in one process; the packaged command at the default limit still has to be run again. To repeat the higher-limit control on a machine whose hard limit permits it, run the command in a subshell with `ulimit -Sn 32768`. No system-wide limit change is needed.

## Cross-household Linux to Windows trial, 18 December 2026

The Dell Ubuntu sender and Windows x64 portable receiver used [9ae4406](https://github.com/Today20092/peerdrop/commit/9ae4406cad059758eeb507b16d508ab75ca4c2d2). Run the [portable test](../../scripts/portable/README.md) with both machines connected to Tailscale. PeerDrop reported direct delivery for both files. Tailscale reported a direct peer connection during the larger transfer. Count this as VPN evidence only.

| Synthetic file | Sender time through receipt | Effective MiB/s | Receiver SHA-256 |
| --- | ---: | ---: | --- |
| 1 MiB | 0.284067 s | 3.5203 | Matched |
| 100 MiB | 10.249170 s | 9.7569 | Matched |

Each size ran once with a fresh PeerDrop process. The sender timed CLI startup through exit, excluding test data generation and the independent receiver hash check. Both checks passed. This trial establishes connectivity and integrity. A performance comparison needs a second build and repeated pairs.

## Extended portable test, 18 December 2026

The [extended receiver](../../scripts/portable/README.md#extended-comparison) keeps the receiver at 9ae4406 and alternates 5b0395f and 9ae4406 on the sender. A local Linux run completed all 22 transfers. It verified the 1 GiB sample and resumed the final 100 MiB delivery from 38,010,848 bytes after an intentional pause. The sender had last reported 36,962,304 bytes when the pause was requested. These counts measure different events.

Both five-pair sets switched between LAN and Tailscale address ranges on the same host. The runner withheld a speed verdict for both. This exercise checks the runner and recovery. It does not supply a cross-household comparison, a forced disconnect or a 50 GB recovery result.

A [separate five-pair control](transfer/bulk-pairs.json) used the same Linux machine and builds with `bench_transfer.py --case bulk --pairs 5` and the default `local_only` policy. All ten 100 MiB transfers verified. Median effective throughput fell from 135.51 to 133.30 MiB/s (1.63%). The base elapsed-time spread was 8.20% of its median. Neither crossed the investigation threshold.

## Cross-household extended attempt, 18 December 2026

The [first extended run](transfer/extended-vpn-1.json) used the same three packages as the local extended test. The Windows receiver verified nine 1 MiB transfers. The fifth candidate send failed after the Dell retrieved its grant. The receiver's status endpoint also stopped accepting TCP connections while Tailscale ping continued to answer. The operator reported that the receiver had accidentally switched off. The CLI wrapper recorded only a failed command. The four complete pairs are insufficient for a verdict. The 100 MiB, 1 GiB and recovery cases did not start.

On a [fresh session](transfer/extended-vpn-2.json), four 1 MiB files verified. The second base send took 6.95 s. The third base send failed. Both a reference retry and a candidate diagnostic attempt returned `no_route` (exit 6) on the same fifth grant. The control endpoint still reported four verified files. The candidate trace recorded 30,006 ms to failure. This separates control reachability from data delivery but does not identify the cause. Do not combine partial sessions into one comparison.
