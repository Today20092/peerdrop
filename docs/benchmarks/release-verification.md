# PeerDrop v2 release evidence

The [release checks](https://github.com/Today20092/peerdrop/issues/44) cover the systems on the [support list](../support.md). The older trials below date back to [18 December 2026](https://github.com/Today20092/peerdrop/commit/048c9574fe4d97f5e6fb6ba3910effe411236de4) and apply only to the revisions and conditions named in each trial.

## Version 2.0 checks

[The final check](https://github.com/Today20092/peerdrop/issues/44) passed on 29 December 2026 at [`e8623c69`](https://github.com/Today20092/peerdrop/commit/e8623c69f9483badda0ea9615fd3a1f80e115e1a). The draft contract digest was `04add69337b1800847b24200033839d6b591d1cd21f75d280e09f8627455a8af`. The freeze changed the status line and the rules table version. It left the messages, schema and fixtures unchanged. The [new reports](../protocol/compatibility/dashboard.md) give the frozen digest and the build used for each peer.

Both Windows and Linux ran `uv run --frozen --project interop/python python scripts/check.py --force --real-timeouts` from a clean checkout. All 20 stages passed on each system.

| Check | Evidence and limits |
| --- | --- |
| Hosted checks | [Windows, Linux and macOS](https://github.com/Today20092/peerdrop/actions/runs/52520362502) and [four network jobs](https://github.com/Today20092/peerdrop/actions/runs/52520882757) passed. The [site check](https://github.com/Today20092/peerdrop/actions/runs/52500457366) ran on the parent. The only later change was [a browser cancellation test](https://github.com/Today20092/peerdrop/pull/319). |
| Applications and browsers | Windows passed 193 app and peer tests and 95 browser tests. Twelve browser tests skipped because Windows WebKit lacked the required file storage. Linux under WSL passed 193 app and peer tests and 107 browser tests. |
| Command and Python | Each passed 927 checks on Windows and again on Linux. All 20 greeting checks passed. None of the 107 stable rules requires an experiment. |
| Browser roles | [Chromium and Firefox](../protocol/compatibility/README.md#full-browser-run-29-december-2026) agreed on the 918 checks per storage mode. Neither mode is complete. |
| Frame readers | Python, Node, Bun, Go, Dart and Swift each gave the expected answers to all 114 [control frame cases](../../interop/python/tests/test_lexical.py) on Linux. This checks frame syntax only. |
| Archived build trial | The [original client](../protocol/agent-build-trial.md) still fails two sender checks and one receiver check. It mishandles progress in both roles and `no_answer` when sending. The [corrected copy](../protocol/compatibility/README.md#progress-in-the-archived-client) passed all 262 supported sender checks and 369 supported receiver checks. |
| Programs working together | The [live matrix](../protocol/compatibility/pairs.md#published-windows-and-linux-commands-28-december-2026) passed 74 checks on each system with no lost claims. It included 0.1.0 and 0.2.0. A browser refusing a local relay still counts as unsupported. |
| Routes and discovery | All 76 local network checks passed. Two simulated network changes each stopped transmission in 160 ms with zero bytes on the excluded interfaces. A software QR image and manual entry each led to a verified 256 KiB transfer. Refusal, cancellation and isolation also passed. These were software tests without a camera or phone. |
| Recovery and scale | All 60 Linux [recovery cases](recovery.md) passed with matching hashes and no duplicates. The [paging test](paging.md) covered 25,000 and 250,000 entries. The larger manifest took 3.5 seconds and peaked at 277 MiB of heap. |
| Agents | The seven fixed command sequences passed three times. The [earlier trials with agents](../protocol/agent-trials.md) predate later changes to the command and its skill. No new paid trial ran. |
| Review | [Two AI models](../audits/2026-12-27-ai-security-reviews.md) reviewed `625924ec`. The findings were triaged. No outside person reviewed PeerDrop. Spoken codes, pairing and [experiments](../extensions.md#where-the-experiments-are-now) stay off by default. |

### Windows recovery and endurance, 29 December 2026

Both processes stopped halfway through a 50 GiB loopback transfer. After damage to the partial file, recovery retransmitted 32 KiB. The receiver saved one file with the expected BLAKE3 digest and no duplicate. Recovery took 3,854.14 seconds. This run tested correctness on a local NTFS hard drive. It cannot measure network throughput.

The [three-hour soak](soak.md) used seed 345 and a 256 MiB storage limit. Over 10,825 seconds it completed 3,781 cycles with 1,232 dropped connections and 1,248 restarts of peer B. No unfinished bytes remained. The resource samples cover peer A only.

The [support list](../support.md) separates the Android runs on older builds
from untested platforms including iOS. The owner moved the remaining device
and Waft comparisons to [#277](https://github.com/Today20092/peerdrop/issues/277).
They do not hold up 2.0.

## Windows WebKit receipts, 28 December 2026

On Windows the local checkout `538682b1` combined #283 at `2578c78f`,
#285 at `7f037b00`, #302 at `cf461016` and #304 at `47455bad`, with the
compatibility dashboard regenerated. It passed the bundle check and one native round trip in
each of Chromium headless shell 161.0.8219.4, Firefox 162.0.1 and
WebKit 27.2 with Playwright 1.66.1. All three used the same revision
of the page, WebAssembly, native helper and tests.

While checking [#89](https://github.com/Today20092/peerdrop/issues/89), the
browser-to-Rust leg of the [native exchange](../protocol/compatibility/pairs.md#native-rust-library-and-browser)
hit the test's 20-second deadline. We repeated the round trip 16 times on
Windows with Playwright WebKit and the local relay, continuing to observe
after a timeout. All 16 saved the correct 1,048,579 bytes. Twelve return
receipts took 6.52 to 6.61 seconds and four took 44.80 to 46.83 seconds.

In a separate slow run the page reported `all_sent` at 6.205 seconds and
the receipt at 44.235 seconds. The cause of the delay is unknown.
`all_sent` means the sender handed the data to the transport. It does
not prove delivery. The test now allows 20 seconds to reach that event or
finish, then up to 60 seconds for the matching receipt. It still requires
`saved`, a successful receiver exit and identical file contents. The whole
round trip keeps its 120-second limit.

The revised check passed another 16 of 16 runs, including four waits of
over 20 seconds after `all_sent`. The longest was 39.212 seconds. In 16
separate WebKit-to-Chromium round trips the longest wait for WebKit's
receipt was 1.814 seconds. These timing runs used the page from
`47455bad` with the native helper from the combined checkout. They
measure the wait separately from the single-revision check above.

On 29 December we repeated both tests on Windows with the integrated source
tree `9768c5ce709b` and Playwright 1.66.1.
All 16 native and 16 browser round trips passed. The longest receipt wait
after `all_sent` was 32.766 seconds with Rust and 0.913 seconds between
pages. WebKit on Windows does not establish Safari support.

## Windows and Linux on a real network, 27 December 2026

[#34](https://github.com/Today20092/peerdrop/issues/34) between two computers: 50 GiB killed in the middle in both directions, 249,000 folders, 10,000 small files, transfers at the same time, a relay, and two simulated slower networks. [Results, budgets and what is not measured](real-network.md).

## Apple Silicon MacBook Pro, 25–26 December 2026

Tested [3748a91](https://github.com/Today20092/peerdrop/commit/3748a913d4655cb3b9f8ec0a5afb884296e4676c) on macOS 27.2.1 arm64 with Rust 1.100.1 and Python 3.14.0. The peers used generated files and temporary homes. Other builds ran at the same time, so these runs cannot establish a change in speed.

The first completed `python3 scripts/check.py --force` run failed. Rust passed 529 tests plus three busy-receiver tests. Python passed 2,012 tests with three skips. The live exchange passed 86/88, and the browser suite could not find its Chromium build. Both live failures came from the Rust-to-Python cancellation sequence. The sender exited successfully after the receiver requested cancellation. Delaying the receiver by 100 ms reproduced that outcome. The next transfer exited with the expected code 7, but the first transfer had left a saved file.

The second run passed 88/88 live checks and 24 browser tests with 40 skips. One Rust test failed while the large recovery benchmark ran. In `v2_small_batch`, `batch_of_100_with_1_stopped_in_flight_saves_99_without_stalling` exceeded its 10-second wait for completion. The first focused rerun timed out too. Three more passed without changing the test. After the recovery benchmark finished, the same test and its unsavable-commit counterpart both passed three consecutive runs. The cause remains open.

On the third run both files in `a_capped_rate_holds_over_every_stream_and_times_nothing_out` were saved. The measured rate of 12,548 bytes/s fell below the test’s minimum of 80% of 16 KiB/s. The unchanged test passed alone in 15.866 seconds.

The fourth run passed in 716 seconds with `NEXTEST_TEST_THREADS=2 TOKIO_WORKER_THREADS=2 python3 scripts/check.py --force`. It used the original tests at `3748a91`. The earlier failures remain relevant even though this run passed.

### Intermittent failures ([#89](https://github.com/Today20092/peerdrop/issues/89))

From `interop/python`, ran `python -m pytest -q -W error::RuntimeWarning` in a fresh process for each repetition. A reset that triggered a replay would fail the run.

| Test selection | Passed |
| --- | ---: |
| `tests/test_conversations.py::test_v2_scenario[a_decline_between_two_pages]` | 100/100 |
| `tests/test_v2_receipt.py::test_a_crash_around_the_final_name` (three crash points, with and without ranges) | 72/72 |
| `tests/test_v2_nearby.py::test_an_offer_whose_local_path_only_flashes_is_not_refused` | 12/12 |

Both replay guard tests and all 14 tests in `tests/test_perf.py` passed. The original paged-decline reset did not recur.

In Rust, `a_peer_that_was_here_a_moment_ago_is_nearby_at_once_and_no_other_is` passed 30/30 fresh runs with two processes at a time. The three-second deadline stayed in place. This did not reproduce the Windows timeout. `a_path_lost_during_a_pause_closes_at_once` passed 60/60 fresh runs with three processes at a time.

The paused-fetch test timed out in five of nine runs. A process sample showed the share still building its outboard during retry. Hashing the two 1 GB files can consume the same 60 seconds that the test allows for the first resumed bytes.

Separate checks of the two test fixes passed on this Mac. Each branch also passed the full workspace check.

- [#160](https://github.com/Today20092/peerdrop/pull/160) at `48574b6` uses two 128 MiB files and checks that the small file is saved and the partial grows on retry. Eight sequential runs passed. A forced timeout left no retry process. The pause-close case passed another 60/60 runs with the new diagnostic.
- [#161](https://github.com/Today20092/peerdrop/pull/161) at `c376999` waits for the sender’s reply before closing standard input. Closing it earlier could end the transfer before the cancellation arrived. With a 100 ms delay, the focused live selection went from 17/19 to 19/19. It also passed 19/19 at 500 ms and 1,000 ms each. Both complete live runs on that branch passed 88/88.

For the [speed check](perf.md), a temporary driver used `scripts/perf.py` to run the same optimized `ttfb` binary as base, candidate and base again on loopback. With no delay it returned `noisy`. With `--slowdown 20` it returned `quiet` despite an increase in candidate p95 startup to 41.5 ms against 26.7 and 20.4 ms. That increase was within the configured 110% tolerance. With `--slowdown 100` it returned `slower` in both rounds. None of these trials reproduced the hosted false alarm.

### Native compatibility ([#44](https://github.com/Today20092/peerdrop/issues/44))

An initial run on the external drive stalled during heavy I/O. `scenario.a_sender_that_tells_how_far_it_is_gets_time` failed before the run was interrupted. A fresh run on the internal SSD passed that case. The table covers the complete rerun only.

Ran [kit 1.1.0](../protocol/conformance.md) with `--jobs 4`, one role at a time, using the four native adapters in [compatibility.py](../../interop/python/compatibility.py). The matrix was `2.0-draft.1` and the contract BLAKE3 prefix was `bf3eaaf441d2`.

| Peer | Passed | Failed | Unsupported |
| --- | ---: | ---: | ---: |
| Rust CLI | 881 | 0 | 0 |
| Python full peer | 881 | 0 | 0 |
| Independent minimal sender | 260 | 2 | 182 |
| Independent minimal receiver | 366 | 1 | 270 |

The [schema](../protocol/schema/peerdrop-v2.schema.json) requires exactly one non-null form of `progress`. Passing the payload of the [`progress with both forms` fixture](../protocol/fixtures/control-v2.json) directly to the [trial client's parser](../../interop/clean-room/app/peerdrop_lite/wire.py) reproduced the failure without a network. The parser accepts both `phase` and `items` together. It agrees with the schema when either field is removed or both are removed. Keep both failures against the [original trial client](../../interop/clean-room/README.md). Its documented `exchange.py` trial passed all four file transfers, one in each direction with Rust and Python.

Comparing with the four [published native reports](../protocol/compatibility/README.md) at `ad485443f853` raised one new failing rule, `answer.decline_heard`. The trial sender failed the new `scenario.a_decline_no_answer` check. Its [decline handler](../../interop/clean-room/app/peerdrop_lite/send.py) reports `internal` for an unknown reason. [§6.4](../protocol/peerdrop-v2.md#64-accept-and-decline) describes this fallback for clients that predate [#126](https://github.com/Today20092/peerdrop/pull/126).

### Browser samples

Playwright 1.66.1 ran the [browser adapter](../../interop/python/adapters/browser_peer.py) through a loopback relay. All selected tests passed, with no unsupported cases in these samples.

| Browser | Durable storage | Download | Public vectors | Transfer selection in `compatibility.py` |
| --- | ---: | ---: | ---: | --- |
| Firefox 162.0.1 | 8/8 | 8/8 | 81/81 | `SOME` with `--firefox` |
| Chromium 161.0.8219.4 | 12/12 | 8/8 | 81/81 | `BROWSER` |

Ran the public vectors separately with `--vectors` and one job. They check link parsing, address hints, fingerprint and route calculations. Four Firefox vectors failed in an interrupted run under storage pressure. All four passed in the complete serial rerun above. The cause is unknown.

Chromium's durable sample verified that a saved file survived a crash and a partial file was reused. Firefox crash recovery and native Safari remain unverified. With the ordinary browser build, both browsers received a generated 1 MiB file from Rust in each storage mode and matched its SHA-256. Each also sent 1 MiB back to the Rust SDK, received a `saved` receipt and produced matching bytes.

### Packaging and scale

- [#41](https://github.com/Today20092/peerdrop/issues/41) passed `cargo package --locked -p peerdrop -p peerdrop-cli`. Both extracted crates identified the tested commit and neither depended on an external `swarm-discovery` or registry patch. The [packaged discovery test](../../.github/workflows/check.yml) received all 4,096 bytes outside the workspace on macOS. The [clean-room consumer](../../scripts/peerdrop-clean-room.sh) exchanged 5,000,000 bytes each way with the CLI installed from Git, then again with the archived CLI. All four files matched byte for byte. Registry publication and installation remain untested.
- The local installer and smoke test passed. A wrapper resumed [packaging](../../scripts/package.py) after a storage interruption, used `--local` for transfers and ran the second build from a Git archive. Both arm64 archives were byte-identical (11,168,409 bytes, SHA-256 `87ac825761ecabd6cb2bdfe68477f10a4a1192204d393f1460a4e857c6c54b80`).
- [#34](https://github.com/Today20092/peerdrop/issues/34) passed `cargo test --locked -p peerdrop --bench paging`. Additional peak heap for both peers was 24 MiB in all three 25,000-item runs and 276 MiB in one 250,000-item run, below the 34 and 329 MiB investigation thresholds. The [paging benchmark](paging.md) checks directory metadata on loopback.
- [50 GiB interrupted recovery](recovery.md#apple-silicon-run-26-december-2026) passed on the internal SSD. After both peers were killed at 25 GiB and a saved group was damaged, only 32 KiB of payload repeated. Exactly one file arrived with the expected BLAKE3 digest.
- The [recovery soak](soak.md) passed 100 cycles in 308 seconds with `cargo bench --locked -p peerdrop --bench soak -- --seed 345 --cycles 100`. The run included 33 mid-transfer interruptions, 27 lost receipts and 40 uninterrupted sends. Every file arrived once with the expected digest. From warmup to the final sample, allocated bytes fell from 845,637 to 692,414, open descriptors stayed at 13, tasks fell from ten to seven and storage grew from 9,558 to 48,076 bytes. No partial bytes remained.

For the CLI trials, start a debug receiver with `serve --local --route-policy local_only --port 0`. Give each sender a separate home and one-use `--into` link. Run `send DIR --to LINK_FILE --protocol 2 --local --route-policy local_only --attempts 1 --timeout 30m` (5 minutes for concurrent sends). Fill each file by repeating its four-byte little-endian index, starting at zero. Measure from sender launch to exit, take peak RSS from `wait4`, then compare every relative path and SHA-256 digest.

| Same-Mac workload | Files verified | Elapsed seconds | Peak RSS, sender / receiver |
| --- | ---: | ---: | ---: |
| One 10,000-file directory, 1 KiB each, internal SSD | 10,000/10,000 | 109.064 | 53.27 / 66.86 MiB |
| Two simultaneous directories, 32 × 1 MiB each, external SSD | 64/64 | 17.246 | 37.19 and 37.02 / 126.55 MiB |
| Same pair, second run | 64/64 | 16.911 | 38.33 and 38.97 / 118.16 MiB |
| Same pair, third run | 64/64 | 25.623 | 36.30 and 38.33 / 120.52 MiB |

No run produced extra files. In all three paired trials, the receiver reported both starts before either completion. The spread was 51% of the median, above the 20% limit. There was no paired baseline. An earlier 10,000-file attempt on the external drive stopped during input generation under storage pressure.

### Separate relay experiment ([#106](https://github.com/Today20092/peerdrop/issues/106))

Ran `peerdrop relay run --address 127.0.0.1 --bind 127.0.0.1 --port 0 --no-port-mapping --insecure-http --save` in a temporary home, then `relay stop`, `install`, `status` and `uninstall` twice. A wrapper validated the generated plist with `plutil`, gave the job a unique label and omitted `-w` before invoking the system's `launchctl`. The job started with the saved settings, stopped and disappeared. The second uninstall found no job file. This leaves persistent login behavior and the unmodified install command unverified.

## Apple Silicon MacBook Pro, 21 December 2026

Tested [80127dc](https://github.com/Today20092/peerdrop/commit/80127dc3b8371a6493456c22b6541c9ed1f02adc) on macOS 27.2.1 arm64. The workspace check **failed**. Use these results only for the named cases. Other builds ran on the Mac, so the timings below are single observations. The tests used generated files and temporary homes.

### Workspace and intermittent failures ([#89](https://github.com/Today20092/peerdrop/issues/89))

With `CARGO_INCREMENTAL=0` and `CARGO_PROFILE_DEV_DEBUG=line-tables-only`, the first `python3 scripts/check.py` used Rust 1.94.0. Clippy rejected `nonminimal_bool` in `state.rs`, the WebAssembly target was missing and the Python receipt test below failed. The Python tests from the first run were still running when the stable run started.

With stable Rust 1.100.1 and LLVM 22 on PATH, `python scripts/check.py` finished in 1,274 s. Formatting, lint, types, benchmarks, WebAssembly and the browser bundle passed. Python passed 1,949 tests with two skips. Chromium passed 24 browser tests with 40 skips. Rust passed 475 of 477 tests plus all three busy-receiver tests. The live exchange passed 87 of 88 checks.

- Ran `.venv/bin/python -m pytest -q -W always 'tests/test_conversations.py::test_v2_scenario[a_decline_between_two_pages]'` from `interop/python` in 100 fresh processes without synthetic load and 100 with eight busy Python processes. Focused Rust repeats ran concurrently. All 200 passed without a replay warning. Both replay guard tests passed. Keep the [existing retry](https://github.com/Today20092/peerdrop/pull/98) because a reset leaves the application code unobserved. A second reset, a wrong code or a timeout still fails. The cause of the earlier macOS reset remains unknown.
- Repeated `cargo nextest run --locked -p peerdrop --test private -p peerdrop-cli --test cli` with `a_fetch_is_paused_stopped_in_part_and_goes_on_later` and `a_file_goes_by_the_private_relay_and_the_private_lookup` selected and `PEERDROP_TEST_SILENCE=8`. The paused fetch timed out waiting for partial data in the suite, then passed 5/5. The private relay test saw a direct path first in the suite and in 1/5 repeats. A connection can switch paths before the sender starts reporting them. [#117](https://github.com/Today20092/peerdrop/pull/117) at `be11fa4` isolates the relay, checks its byte counter and checks every reported path. All eight private tests and 20 extra repeats of the new case passed, as did formatting and Clippy for that target.
- `pytest -q 'tests/test_v2_receipt.py::test_a_crash_around_the_final_name[before the answer-False]'` reported `not_delivered` after restart in the first suite and before the simulated crash in 2/25 separate runs. Another 40 runs instrumented for authorization failures passed. The cause remains unknown.

### Same-machine interoperability ([#44](https://github.com/Today20092/peerdrop/issues/44))

Ran `uv run --frozen --project interop/python python interop/python/compatibility.py --out <temporary-directory>` with kit 1.1.0, matrix `2.0-draft.1`, contract BLAKE3 prefix `d6b2613b49a0`. Counts cover automated checks only.

| Peer | Passed | Failed | Unsupported |
| --- | ---: | ---: | ---: |
| Rust CLI | 880 | 0 | 0 |
| Python full peer | 880 | 0 | 0 |
| Independent minimal sender | 260 | 1 | 182 |
| Independent minimal receiver | 366 | 1 | 270 |

Both independent roles failed `progress_with_both_forms`, as initiator and acceptor respectively. Leave those failures open against the [unmaintained trial client](../../interop/clean-room/README.md). Its documented `exchange.py` command passed all four directions with Rust and Python. The Rust–Python live failure was a tokenless `private_only` send to a `private_only` receiver that returned `unauthorized`. Rerunning `uv run --frozen --project interop/python python interop/python/live_v2.py --peer target/debug/peerdrop` passed 88/88 in 146 s.

Four focused nextest cases in `nearby` and `cli` passed twice without sudo, covering slot discovery, both sends by ID and dialing the observed address. Local Network privacy allowed mDNS for this process on this Mac. Discovery between two LAN devices and behavior after denying permission remain unverified.

**Browser sample.** Chrome 159.0.8154.112 and Playwright WebKit 27.2 each exchanged a generated 1 MiB file with native Rust through the loopback relay from `target/debug/examples/web relay`. A temporary driver used `WebPeer` and `browser.bench_relay.storage` with one run per mode. Both SHA-256 checks passed per browser, in OPFS and download mode. In reverse, a temporary SDK receiver used `Server::accept` on a relay-only endpoint restricted to the test sender. Each browser got a `saved` receipt and the bytes matched.

Chrome also sent to the CLI through the default relay with a one-use token. A tokenless attempt produced no approval prompt. WebKit reported that the default relay did not answer. A separate private TLS relay trial reached ready with certificate checks disabled for the test browser, but the CLI never prompted. Safari 27.2 refused the WebDriver session because Remote Automation was disabled. Safari and Firefox on this Mac remain unverified.

### Packages ([#41](https://github.com/Today20092/peerdrop/issues/41))

`cargo package --locked -p peerdrop -p peerdrop-cli` packaged and verified both crates together. No `[patch.crates-io]` override or external `swarm-discovery` dependency was present. Following the [extracted-package check](../../.github/workflows/check.yml), `cargo test --locked --lib mdns::swarm::receiver::tests::large_discovery_datagram_arrives_in_full -- --exact` passed outside the workspace. `scripts/peerdrop-clean-room.sh` installed the CLI from this Git revision and built a separate library consumer. Both 5,000,000-byte files matched byte for byte. Registry installation and publication remain untested.

### Mac and Windows on separate networks ([#116](https://github.com/Today20092/peerdrop/issues/116))

Both machines used `80127dc`. Windows 11 ran `peerdrop serve` with automatic routing. The Mac used `--trace-out`. Each original link contained zero IP, hostname and relay hints. Times include connection setup. Rates use payload MiB divided by elapsed seconds.

| Operation | Result | Observed path | Seconds | MiB/s |
| --- | --- | --- | ---: | ---: |
| Send 20 MiB, auto | Saved | Relay → shared → public → shared | 11.248 | 1.78 |
| Send 20 MiB, direct_only | no_route, exit 6 | None | 33.043 | — |
| Same payload, direct_only, one added address | Saved | Shared | 6.853 | 2.92 |
| Fetch 200 MiB, auto | Killed after 18,693,706 bytes of reported progress | Relay → shared → public → shared → public | 63.054 | ≥0.28 |
| Retry same fetch ID | Saved once, SHA-256 matched Windows | Shared and public direct, 12 switches | 781.507 | 0.23 |
| Fetch 200 MiB, direct_only | no_route, exit 6 | None | 33.035 | — |

Used `peerdrop send FILE --to LINK_FILE --route-policy POLICY --id ID`, `peerdrop fetch --from LINK_FILE --into DIR --route-policy POLICY --id ID` and `peerdrop retry ID`, with distinct IDs for independent runs. Send success means the receiver acknowledged one saved item. The retry reported 190,464,000 bytes to transfer out of 209,715,200, so 19,251,200 bytes were reused. The retry rate uses the remaining bytes. The interrupted rate uses the last progress sample. The retry reply omitted `resumed_bytes`, so the calculation uses the trace total and the verified file size. The send times for the two successes come from the trace. The other times are wall clock. The controlled send overlapped the retry.

“Shared” is the CLI's shared-address classification. A Tailscale ping to the address used by the auto send answered in 43 ms without DERP. A temporary SDK program discarded the token before probing the same peer at that socket. `Node::probe_v2` with `direct_only` answered in 6.15 s without lookup and 6.19 s with lookup. The control added that socket to a temporary copy of the send link. Only link file paths were passed to the CLI.

This Mac could dial the Tailscale socket when given it. The original Windows links supplied no socket, and lookup alone did not establish a direct route in either direction. [Token creation](../../crates/peerdrop-cli/src/tokens.rs) copies the running server's addresses when they are available. For the next comparison, create the link after the server reports ready and verify the address count before sending. The Linux receiver in #116 reportedly advertised a shared address, so its failure remains unexplained.

## Controls for the next comparison

Use these investigation thresholds for #34 and experiments #35–#38. They do not change CI tolerances or promise performance on other hardware.

- Alternate base and candidate on the same idle host for five paired runs per workload and route. Reverse which build goes first on each pair. Keep inputs, disk, build profile and peer versions fixed. Record each sample, including failures. Separate cold connections from reused ones and report wire, save and total time independently.
- Require every delivery to match the expected counts and hashes, with zero duplicates or unexpected disconnects. For the [50 GiB damage case](recovery.md#large-interrupted-file), require at most 32 KiB repeated and flag either process above 72 MiB peak working set on the same Windows setup (25% above the larger observed peak). Exclude the generator.
- For [paging](paging.md), flag combined peak heap above 34 MiB at 25k or 329 MiB at 250k (the 27/263 MiB observations plus 25%, rounded up). Keep the existing per-item scaling checks. For [soak](soak.md), keep the 16 MiB heap growth, 32 handle, eight task and 4 MiB storage growth limits and require zero unfinished files.
- For bulk, 10k files and concurrent sends, investigate over 10% growth in median peak memory per process or over 10% worse median elapsed time or throughput against the matching base. Repeat on a second run set before attributing a regression. If base samples span more than 20% of their median, mark the comparison inconclusive and repeat. Do not pool platforms or substitute heap for resident memory.

## Passed within the stated scope

- [x] **Interrupted recovery.** [Windows debug build 562977c](recovery.md#windows-run-18-december-2026), one 50 GiB loopback run. Both peers stopped halfway and the partial file was damaged. [The result](recovery-large-windows.json) matched BLAKE3 with zero duplicates and 32 KiB retransmitted. Peak memory was 44.1 MiB sending and 57.6 MiB receiving. Exclude this run from network comparisons.
- [x] **Sustained recovery.** The [three-hour Linux soak](https://github.com/Today20092/peerdrop/actions/runs/50162493513) succeeded at [0c48923](https://github.com/Today20092/peerdrop/issues/95#issuecomment-7821995152). The [soak checks](soak.md) cover disconnects, killed peers, lost receipts, retries, heap, descriptors, tasks, storage growth and unfinished files. [#99](https://github.com/Today20092/peerdrop/pull/99) also records 24 short Windows recovery cases and 60 receipt crash tests.
- [x] **Packaged discovery and archives (#41).** [#96](https://github.com/Today20092/peerdrop/pull/96) carried the discovery fix into the extracted library and verified a 4,096-byte datagram on Windows. All five [package jobs](https://github.com/Today20092/peerdrop/actions/runs/50230123857) passed at `abbf1ce` across Windows, Linux and macOS, including the [separate project and archive exchange](../../.github/workflows/package.yml). Follow the [release order and rollback procedure](../versioning.md#registry-release-checklist) for registry installs.

## Partial evidence

The [later Waft comparison](https://github.com/Today20092/waft/actions/runs/50224193714/job/154898649712) at `63bd601` changes the picture. Main and v2 reached 375.8 and 392.5 MiB/s on the shared runner, respectively. The 10k-file wire phase still took 948 vs 1,503 ms and peak memory was 151,956 vs 175,980 KB. [Waft #670](https://github.com/Today20092/waft/pull/670) changed the writer and source traversal. Keep those revisions separate from the earlier measurements below. Prioritize repeating the wire and memory comparison on idle hosts before tuning bulk throughput.

The [QUIC window experiment](windows.md) isolates flow control from file handling. All 28 Windows loopback samples passed. Use the Linux delay and loss profiles as controls before repeating on physical links.

- [ ] **Waft comparison ([#34](https://github.com/Today20092/peerdrop/issues/34)).** [Windows, five samples per side](https://github.com/Today20092/peerdrop/issues/95#issuecomment-7821773472), Waft `d4e71835` vs `e978c683`, covered tiny and large sends, pairing, counts and 10k files. Counts passed. Folder time rose from 15.20 to 20.83 s and peak memory from 108,456 to 136,316 KB. Large sends improved on Windows but slowed on the [shared Linux runner](https://github.com/Today20092/peerdrop/issues/95#issuecomment-7822021318). Repeat on idle hosts, isolate memory by workload and separate wire and save time. Include 25k/250k metadata on both Waft revisions. The [desktop paging samples](android.md#separate-desktop-metadata-measurements) and [offer preparation experiment](https://github.com/Today20092/peerdrop/pull/98) measure PeerDrop separately.
- [ ] **Network controls (#34).** The same Windows comparison measured simulated 50/100 ms delays, 100 ms with 1% loss and a local relay. Keep [compression](compression.md), [reuse](content-reuse.md) and [mixed sends](recovery.md) separate from physical results. Set memory and success limits before repeating. Vary aggregate send, connection receive and stream receive windows independently, then stream count. Check loss disconnects. [LAN, relay and simulated lossy links](real-network.md) are measured. Direct WAN is not.
- [ ] **Fault coverage.** The [CLI report](../protocol/compatibility/peerdrop-cli.json) at `867a37e` passes all four mandatory cancellation rules in §6.7. The [Android trial](android.md#recovery-26) covers pause and storage faults. Verify expiry and cleanup of the unrelated 25 MiB partial that survived retries after an earlier timeout.
- [ ] **Flaky checks ([#89](https://github.com/Today20092/peerdrop/issues/89)).** The [receipt test fix](https://github.com/Today20092/peerdrop/pull/119) held across the Mac repeats. Verify the paused-fetch fix under load and investigate the Windows pause-close and recent-peer failures, the original paged-decline reset and intermittent speed drops.
- [ ] **One Android phone (#26).** [#100](https://github.com/Today20092/peerdrop/pull/100) used `867a37e` plus the trial host and pause changes. Five outputs matched SHA-256 after backgrounding, force-stops, directory denial and injected quota failure. [Direct LAN](android.md#direct-lan-samples-34) covered one 10k directory and three 48 MiB sends. Repeat with provider permission revocation, controlled Wi-Fi with VPN off/on and concurrent phone and desktop sends.

## Release record

The [release record](https://github.com/Today20092/peerdrop/issues/45) tracks the [archive checksums](https://github.com/Today20092/peerdrop/releases/tag/v0.3.0), clean installs of both registry packages and the [Waft version pin](https://github.com/Today20092/waft/issues/634). The [Waft integration trial](https://github.com/Today20092/waft/pull/652) used an earlier build. [Waft #651](https://github.com/Today20092/waft/issues/651) tracks the app's own platform checks and release.
