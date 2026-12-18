# Android receiver trial, 18 December 2026

A physical Samsung Galaxy S25 Ultra (SM-S938U, Android 17, API 37, build CP2A.260605.016) received PeerDrop v2 files from Windows 11 Pro 10.0.26200. Both commands were development builds based on `867a37e`, with the [Android trial host and background pause option](../../scripts/android/README.md) on the receiver. The app ran in its own sandbox. ADB installed the app and copied the test link. PeerDrop carried the payloads over QUIC.

## Recovery (#26)

The 320 MiB input repeated one random MiB 320 times. The 48 MiB input used its first 48 MiB. We kept the same sender home, transfer ID, receiver identity and destination through each retry.

| Trial | Observed result |
| --- | --- |
| Home during a 4 MiB/s capped send, then force-stop and reopen | Android reported `paused`. Windows lost the connection. A retry before the sender exited returned `busy`. The subsequent retry reused 22,802,132 bytes. |
| Force-stop during the 6 MiB/s retry, then again during the 8 MiB/s retry | The next attempts reused 47,406,968 and 61,487,960 bytes respectively. The uncapped retry reported `arrived` with one saved item. The inbox held exactly one copy of the large file. |
| Remove write access to the inbox during a 48 MiB send | The final save failed with `not_saved`. Restoring access and retrying alongside the large retry saved one correct file. |
| Inject EDQUOT on positional writes from 16 MiB onward | The sender reported `items_failed` with item reason `storage_full`. No final file appeared. |
| Send both inputs as a new delivery at 8 MiB/s on the LAN, then go Home after the smaller file was published | Windows reported one saved and one paused. After a process restart the retry reused 75,915,952 bytes of the larger file. |

After removing the quota marker we retried the quota and two-item deliveries concurrently. Both arrived. The two-item result counted 126,247,600 reused bytes including the saved file. The inbox contained three large files and two small files, one per requested delivery. No retry added a copy. All five SHA-256 hashes matched the sources in addition to PeerDrop's digest checks.

The failed quota and permission trials left no additional partial payload after failure. A separate initial 12-second timeout left a 25 MiB partial. The receiver retained that unrelated partial across retries.

| Bytes | SHA-256 |
| --- | --- |
| 335,544,320 | `a3c55de189173f86d6e2d271ebc5887eefd4e9d19f9ae3567435e064a1190e41` |
| 50,331,648 | `a583b958ca936a1620d3252a87e265107e59a624962728c73878b4a3230062d5` |

## Direct LAN samples (#34)

Use `peerdrop send NAME --id NAME --local --route-policy local_only --to link --progress --attempts 1 --timeout 10m` once per fresh name. We timed process launch through exit with a Windows stopwatch and sampled the sender's peak working set every 100 ms. The tiny directory contained 10,000 files named 1 through 10000, each holding its number as a four-byte little-endian integer. The other samples used separate names for the 48 MiB input.

| Input | Elapsed seconds | Observed peak working set in bytes |
| --- | ---: | ---: |
| 10,000 files | 17.498 | 55,877,632 |
| 48 MiB, first | 4.128 | 38,588,416 |
| 48 MiB, second | 3.879 | 38,744,064 |
| 48 MiB, third | 4.181 | 38,834,176 |

All four commands exited successfully. The phone held 10,000 files in the directory and all three bulk hashes matched. Other checks were running on the PC. These are end-to-end samples with no baseline or regression threshold. The recovery runs with only `--local` saw both LAN and VPN addresses and are excluded.

## Separate desktop metadata measurements

The Windows `cargo test --locked -p peerdrop --bench paging` workload ran during the trial. It uses two peers in one process with folder-only offers. Three runs at 25,000 items took 2.5, 2.6 and 2.5 seconds with 27 MiB peak heap. At 250,000 items the run took 37.3 seconds with 262 MiB peak heap. These figures say nothing about phone memory.

## Limits

This tests the debug host, not Waft. Its standalone native process logs caught Android context lookup panics at startup and continues to serve. We observed the pause outcome, without decoding the encrypted reason on the wire. Force-stop differs from unattended memory reclamation. The directory mode change exercises actual filesystem denial. It does not revoke a document-provider grant. EDQUOT was injected inside the receiver to avoid filling the phone. No iOS device, second phone, WAN, relay, controlled VPN toggle or 50 GB trial was available in this run.

## Emulator round trip

A separate trial on the changes based on `452775e` used an Android 17
x86-64 emulator with 16 KiB memory pages and a Windows 11 host. The
[fixture driver](../../scripts/android/roundtrip.py) gives the application two
one-use link files in its sandbox. Android initiates both connections,
fetches 8 MiB, then sends that file back. Only the links travel over ADB.
The payload travels over direct QUIC with `--local` and negotiated
`--experimental-compress`. The input mixes 4 MiB of repetitive JSON lines
and 4 MiB of deterministic pseudorandom bytes.

Both debug and optimized builds reported `arrived` in both directions.
Windows compared all 8,388,608 returned bytes with the source. The arm64
and x86-64 test packages both built and passed APK signing and 16 KiB
alignment checks. Only the x86-64 package ran in this trial. These checks
exercise the CLI in a sandbox. They do not measure radio speed, battery
life or background execution on a phone.

The standalone executable starts without a Java context. A diagnostic
backtrace showed concurrent interface discovery in iroh and its router
port mapper reaching `netdev`'s caught context lookup. Disabling the
mapper for offline nodes removed that extra lookup. The final release
test still logged one caught lookup per process. Android apps should
[initialize the JVM context](../bindings.md#mobile-and-desktop-with-uniffi)
before starting the endpoint. Do not rely on a caught panic in builds
with `panic = "abort"`.
