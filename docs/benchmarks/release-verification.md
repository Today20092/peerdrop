# PeerDrop v2 release evidence

Snapshot for [#95](https://github.com/Today20092/peerdrop/issues/95) at [048c957](https://github.com/Today20092/peerdrop/commit/048c9574fe4d97f5e6fb6ba3910effe411236de4), 18 December 2026. **Release approval remains open.** Each pass covers only the named revision and conditions. For each repeat, attach the exact commits, command, platform, route, samples, thresholds, failures, fixes and rerun results.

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
- [ ] **Network controls (#34).** The same Windows comparison measured simulated 50/100 ms delays, 100 ms with 1% loss and a local relay. Keep [compression](compression.md), [reuse](content-reuse.md) and [mixed sends](recovery.md) separate from physical results. Set memory and success limits before repeating. Vary aggregate send, connection receive and stream receive windows independently, then stream count. Check loss disconnects. Report physical LAN, direct WAN, lossy links and relay separately for 50 GB, both metadata sizes, 10k files and simultaneous transfers.
- [ ] **Fault coverage.** The [CLI report](../protocol/compatibility/peerdrop-cli.json) at `867a37e` passes all four mandatory cancellation rules in §6.7. The [Android trial](android.md#recovery-26) covers pause and storage faults. Verify expiry and cleanup of the unrelated 25 MiB partial that survived retries after an earlier timeout.
- [ ] **Compatibility (#44).** At `867a37e` the [reports](../protocol/compatibility/README.md) pass Rust CLI/library and Python. Both independent roles fail malformed progress. Record the disposition of each failure. At `38b1d57` Chromium passed 635 durable and 578 download checks with 138 and 195 unsupported. Firefox passed 97 sampled checks. Complete the listed manual rules and record unsupported cases. The [Windows follow-up](https://github.com/Today20092/peerdrop/issues/95#issuecomment-7821995152) records 51 v1 passes and receiver cleanup in `77777f9`.
- [ ] **Platforms and agents (#44).** [Hosted checks](https://github.com/Today20092/peerdrop/actions/runs/50230123861) passed on Windows, Linux and macOS at `abbf1ce`. [Linux route simulations](https://github.com/Today20092/peerdrop/actions/runs/50230123949) leave physical interface changes on Linux and macOS unverified. Capture both interfaces, rerun public fixtures, check diagnostic redaction and repeat the [seven agent jobs](../protocol/agent-trials.md) on the candidate.
- [ ] **Flaky checks ([#89](https://github.com/Today20092/peerdrop/issues/89)).** #96 changed recent-peer setup and performance comparison logic. Five recent-peer repeats passed. The macOS paged decline passed 200 repeats above. Investigate the remaining receipt and paused-fetch failures, the Windows pause-close failure and intermittent speed drops.
- [ ] **Release materials (#45).** Run the [integration example](../../crates/peerdrop/examples/share.rs) from a clean project. Freeze the reviewed specification, regenerate all reports against one contract, and attach migration notes, support limits and archive checksums for that revision.
- [ ] **One Android phone (#26).** [#100](https://github.com/Today20092/peerdrop/pull/100) used `867a37e` plus the trial host and pause changes. Five outputs matched SHA-256 after backgrounding, force-stops, directory denial and injected quota failure. [Direct LAN](android.md#direct-lan-samples-34) covered one 10k directory and three 48 MiB sends. Repeat with provider permission revocation, controlled Wi-Fi with VPN off/on and concurrent phone and desktop sends.

## Missing sign-offs and trials

- [ ] **Two Android phones (#19).** Record pairing, discovery, hotspot, offline delivery and interrupted recovery. Routerless experiments can follow v2.
- [ ] **Independent security review (#44).** Attach the review, triage findings, verify fixes and list unverified platforms, including iOS, in the support matrix.
- [ ] **Owner decision (#45).** Obtain approval for the exact artifacts, record signed-off checksums, verify registry publication and clean installs in release order, then record the Waft release pin for [Waft #651](https://github.com/Today20092/waft/issues/651). Track [Waft #652](https://github.com/Today20092/waft/pull/652) separately.
