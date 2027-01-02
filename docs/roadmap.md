# PeerDrop v2 work map

The [design notes](draft.md) set the product goals, and [peerdrop-v2.md](protocol/peerdrop-v2.md) is the sole source of truth for wire rules. [Waft #634](https://github.com/Today20092/waft/issues/634) tracks the move of Waft to the released version 2. Waft has run on the draft since 0.16.0.

**Version 2.0** is the stable protocol with its test vectors. [Versions](versioning.md#the-protocol) says how it may still improve. [The final checks](https://github.com/Today20092/peerdrop/issues/44) and [release record](https://github.com/Today20092/peerdrop/issues/45) track the evidence and packages. [What version 2.0 supports](support.md) lists the device tests that remain open in [#277](https://github.com/Today20092/peerdrop/issues/277).

Each heading below is a GitHub tracking parent (`#1`–`#7`), and each row uses its real GitHub issue number. Tickets marked **Post-v2** are experiments or optional extensions that do **not** block v2.0 release (`#44`/`#45`). Tickets `#33` (merged into `#47`) and `#39` (merged into `#38`) were closed to keep the protocol lean.

## Public application interface after v2

[ADR 0001](adr/0001-public-transfer-api.md) guides [#164](https://github.com/Today20092/peerdrop/issues/164). The following work is outside the v2 release gate.

- Use the application contract (#176), host interface (#185) and package tests (#186) to verify a non-Waft consumer. Test upgrades and rollback with an unchanged host (#201).
- Exercise optional adapters (#200) with LocalSend and sendme (#172) and Magic Wormhole (#203). Verify pinned peers separately from native conformance. [Waft #843](https://github.com/Today20092/waft/issues/843) tracks adoption and retirement of duplicates.
- [Holding on a chosen device](protocol/extensions/x-peerdrop-hold.md) (#184) is an optional design experiment. [ADR 0003](adr/0003-offline-delivery.md) defers third-party storage. Implementation, independent testing and outside review remain open.

## Compatibility (`#1`)

| Issue | Ticket | Blocked by | Track / Gate | Outcome |
|---|---|---|---|---|
| `#46` | Define the PeerDrop v2 standalone wire contract | – | v2.0 · Agent | Publish complete standalone `peerdrop-v2.md` + canonical JSON Schema catalog (baseline + 7 core capabilities, exact `PDD2` byte layout, 4×4 route matrix, limits floors/ceilings, SAS math, paged receipts, hex/JSON fixtures). |
| `#8` | Run a minimal cross-app transfer | `#46` | v2.0 · Agent | Implement minimal `/peerdrop/2` baseline in Rust and Python (`hello`, `offer`, `accept`, `decline`, `cancel`, `complete`, `PDD2` `mode=0`), fail-closed checks, and bidirectional live tests. |
| `#9` | Negotiate identity, features, limits and route policy | `#8` | v2.0 · Agent | Separate `peer_id` vs. untrusted labels, hide labels during unauthenticated pairing, exact fingerprint math, full limit bounds (`min` + floors/ceilings), 4×4 route intersection, and fail-closed downgrade tests. |
| `#10` | Publish profile checks | `#9` | v2.0 · Agent | Versioned mandatory/optional/inapplicable role matrix (`minimal-sender`, `minimal-receiver`, `full-peer`, `browser-peer`, `agent-cli`), one-command offline Verification Kit with actionable agent-readable JSON errors, and deliberately failing adapter test. |
| `#11` | Open a universal invitation | `#9` | v2.0 · Agent | `peerdrop://v2/...` (`a=`, `r=`, `h=` with pre-dial policy check), ≤250 B QR budget + non-QR fallback, exact percent-decoding, script-free HTTPS wrapper, and `RFC 8252 §8.1` handler threat model. |

## Connection (`#2`)

| Issue | Ticket | Blocked by | Track / Gate | Outcome |
|---|---|---|---|---|
| `#12` | Find nearby peers offline | `#8`, `#11` | v2.0 · Agent | Deduplicated `v=2` mDNS, accurate LAN vs. VPN/Tailscale/ULA locality, pre-handshake & pending-prompt admission caps (preserving v1's 64-conn cap), and manual/hostname/hotspot fallback. |
| `#13` | Enforce route policy | `#9` | v2.0 · Agent | Pre-dial local policy enforcement, transport-level zero-relayed-payload guarantee for `direct_only` (or reject unsupported), full 4×4 intersection, local suspension on path loss, and independent traffic capture. |
| `#14` | Choose private relays and address lookup | `#13` | v2.0 · Agent | Custom private relays + private pkarr/DNS lookup + DHT toggle + `h=` hints while completely disabling public n0 relays and `dns.iroh.link`, verified by packet capture. |
| `#15` | Exchange by spoken code | `#9` | v2.0 · Agent | Sole owner of the **RFC 9382 SPAKE2 (Ed25519)** exchange + SAS derivation + serverless expiring rendezvous with atomic global 3-guess lockout, restart expiry, and slot-collision handling. Off by default: nobody outside the project has reviewed the cryptography. |
| `#16` | Pair and forget two apps | `#9`, `#15` | v2.0 · Agent | Reuses `#15` SPAKE2 (plus independent QR endpoint verification) for mutual trust persistence, private reconnection, fail-closed key-change warning, and revocation without granting folder access. |
| `#17` | Restrict a grant to one peer and quota | `#9` | v2.0 · Agent | Pre-bound & atomic TOFU peer binding, fresh per-operation token proofs, crash-safe `max_total_bytes`/`max_uses` accounting, live-vs-snapshot pull rules, and private permissions on ALL secret files (Unix & Windows). |
| `#47` | Support persistent multi-transfer connections | `#9`, `#17`, `#24` | v2.0 · Agent | One connection-level `PDD2` stream dispatcher, exact stream-0 vs. new-stream lifecycle, concurrent & bidirectional transfers (including follow-up offers, absorbing `#33`), per-operation auth, and minimal-peer fallback. |
| `#68` | Validate local-only platform guarantees | `#13` | v2.0 · Agent | Each `local_only` promise of §5.1, §5.2, §9.1 and §10.2 has a test that CI runs on Linux, macOS and Windows, or a stated limit. Evidence and what stays unproven: [`local-only-platforms.md`](protocol/local-only-platforms.md). |
| `#18` | Test direct browser feasibility | `#13` | Post-v2 · Agent | Experiment comparing authenticated WebRTC data channels vs. iroh WASM relay (respecting active route policy on fallback) and ship/defer decision. **Deferred** until `#34`: iroh's browser build is relay-only and has no WebRTC transport, and on loopback the page receives at ~6 MB/s while its relay carries ~24 MB/s. [Results](benchmarks/browser-direct.md). |
| `#19` | Test discovery without a router | `#11`, `#12` | Post-v2 · Hardware | Physical mobile offline discovery (Wi-Fi Direct / BLE / MultipeerConnectivity) vs. QR + hotspot fallback report and ship/defer decision. |
| `#106` | Run a volunteer relay | `#14` | Post-v2 · Agent | `peerdrop relay run`, `check`, `status`, `install` and `uninstall`: iroh's relay in the command, with a rate for each device, a rate for all traffic, a data cap for a day or a month, a router port mapping, address discovery on UDP port 7842 a background service, and a certificate for a bare IPv4 address after a clear yes. [Guide](commands.md#run-a-relay-for-others). Not yet shown: a certificate from Let's Encrypt on a real name or address, and a router that answers the mapping. |
| `#107` | List volunteer relays | `#106` | Post-v2 · Agent | The experiment `x-relay-list` (§11.8): entries that each relay signs, a merge that gives every peer the same list, and a reach check before a relay passes an entry on. Off by default: nobody outside the project has reviewed the signing. |
| `#108` | Use volunteer relays | `#106`, `#107` | Post-v2 · Agent | A peer that opts in takes a few relays from the list, probes them and lets the transport choose. Built, off by default. Not yet shown: a whole transfer between two networks through a listed relay. |
| `#109` | Measure volunteer relays | `#106` | Post-v2 · Hardware | A repeatable comparison of a home relay, a loopback relay and the public relay, from more than one place and day, and the web page through a relay with a trusted certificate. [Procedure and results](benchmarks/relay.md). |

## Recovery (`#3`)

| Issue | Ticket | Blocked by | Track / Gate | Outcome |
|---|---|---|---|---|
| `#20` | Build a recovery benchmark | `#8` | v2.0 · Agent | Deterministic fault-injection harness comparing existing v1 prefix-resume control vs. v2 restart-from-zero baseline, measuring wire bytes and disk reread bytes separately. [Results](benchmarks/recovery.md). |
| `#21` | Resume across desktop restarts | `#20` | v2.0 · Agent | Durable atomic checkpoints bound to strong content identity (detecting same-length edits), sparse-extent storage checks, startup disk validation, and bounded crash retention cleanup. [Results](benchmarks/recovery.md#results). |
| `#22` | Verify and repair ranges | `#9`, `#21` | v2.0 · Agent | `PDD2` `mode=1` `bao-tree` (`chunk_log=4`) verified ranges, honest two-path recovery (committed-root Bao vs. uncommitted first-pass), streamed ~0.39% outboard (~195 MB/50 GB) budgeted in storage, sparse repair, and concurrent range streams. |
| `#23` | Pause, cancel and retry selected items | `#9`, `#13`, `#21` | v2.0 · Agent | Wire `pause` (preserving partials) and `cancel` with bounded multi-frame `item_ids`, fresh-attempt resume via `delivery_id`, commit/cancel precedence, and session-rate-limited `progress` with separate deadlines. |
| `#24` | Recover a lost final receipt | `#8`, `#21`, `#23`, `#28` | v2.0 · Agent | Private pre-publish commit intention + startup reconciliation, read-only `delivery_check` / explicit paged `delivery_status` (never `default_status:"saved"`), and truthful sender-local `unconfirmed` vs. `unknown`. |
| `#25` | Survive a network change | `#13`, `#21`, `#23` | v2.0 · Agent | Live interface migration (Wi-Fi/Ethernet/VPN), resuming on approved paths and pausing locally/on-wire (`route_policy`) with zero leaked payload bytes on violation. |
| `#26` | Restore mobile transfers | `#21`, `#23` | v2.0 · Hardware | Signal `pause(reason="backgrounded")` on OS suspension and recover after Android (and available iOS) process death, permission loss, and storage quota limits. [Android trial and limits](benchmarks/android.md) |
| `#27` | Recover browser downloads | `#20`, `#22` | v2.0 · Agent | OPFS / File System Access durable recovery vs. bounded streaming download fallback, honest storage-based capability declaration, reload/corruption/failed-handoff tests. |

## Trees and controls (`#4`)

| Issue | Ticket | Blocked by | Track / Gate | Outcome |
|---|---|---|---|---|
| `#28` | Transfer a very large tree | `#9`, `#29` | v2.0 · Agent | Paged manifests (25k–250k items) with canonical `snapshot_blake3`, explicit `manifest_ack`, upfront cross-page validation before consent/publication, O(n) metadata structures, and explicit paged `accept`/`complete`/`delivery_status`. |
| `#29` | Resolve naming conflicts safely | `#8`, `#9` | v2.0 · Agent | Separate `item.id` from UTF-8 wire paths, fix duplicate-root & sender collisions, TOCTOU-safe open/publish containment (incl. `.peerdrop-partial`), Unicode NFC/NFD + 260-char checks, local-only conflict dispositions (no filename oracle), and pre-publish OS Quarantine matrix. |
| `#30` | Preserve optional metadata | `#9`, `#17`, `#29` | Post-v2 · Agent | Opt-in `x-exec-mode` and `x-symlink` (strictly rejecting escaping/absolute targets, special files, and symlink loops; token-governed). Safe timestamps ship in core `#29`. |
| `#31` | Stream with limited storage | `#8`, `#28` | v2.0 · Agent | Cross-transfer per-drive space reservations counting verified sparse extents + Bao outboard + publication overhead, exact-byte unknown-length limits, zero-byte files, and paged-tree budgets. |
| `#32` | Request and preview selected files | `#9`, `#17`, `#28` | Post-v2 · Agent | Selective paged `fetch` + opt-in out-of-band `x-preview` raster thumbnails with strict dimension, pixel, frame, decoder-memory, and per-session bounds (never SVG/HTML). |
| ~~`#33`~~ | ~~Extend a running delivery~~ | — | Closed | Merged into `#47` (independent follow-up offers on a persistent connection with local app grouping). |

## Performance (`#5`)

| Issue | Ticket | Blocked by | Track / Gate | Outcome |
|---|---|---|---|---|
| `#34` | Measure direct transfer performance | `#8`, `#22`, `#28` | v2.0 · Hardware | Reproducible LAN/WAN/lossy/relay benchmarks covering 50 GB recovery state, 25k/250k metadata, 10k tiny files, concurrent transfers, and QUIC `send_window` vs. `stream_receive_window` tuning. [Two computers on a real network](benchmarks/real-network.md) has the results and the budgets. Only single runs have crossed the internet. What is left does not hold up 2.0. |
| [`#293`](https://github.com/Today20092/peerdrop/issues/293) | Measure real long-distance links, relays, phones and slow disks | `#34` | Post-v2 · Hardware | Let volunteers share results without identifying either device. Report real links separately from simulations and check the choice of eight streams and BBR3. |
| `#35` | Batch small files and disk syncs | `#34` | Post-v2 · Agent | Measure grouped `fsync` + post-publish directory sync over existing streams FIRST; prototype `x-small-batch` wire batching only if stream overhead stays material. Step 1 built. Step 2 is built too, off by default; whether it goes on waits for `#34`. [Results](benchmarks/many.md). |
| `#36` | Adapt concurrency, scheduling and rate limits | `#34` | Post-v2 · Agent | Preserve existing `accept.items` order, benchmark small-item slot reservation against 4-large-file starvation, test optional `--max-rate` without timeouts, and evaluate adaptive concurrency. [Results](benchmarks/scheduling.md). |
| `#37` | Evaluate bounded compression | `#34` | Post-v2 · Agent | Experiment with per-item `x-compress-zstd` (never cross-item), entropy skip, zip-bomb output/memory caps, and ship/defer decision. Opt in on both peers in Rust, Python or the CLI. The LAN results depend on the data. Keep the default off pending WAN, relay and low-end device testing. [Results](benchmarks/compression.md). |
| `#38` | Reuse authorized content and changed ranges | `#22`, `#34` | Post-v2 · Agent | Unified experiment (absorbing `#39`) for strictly scoped authorized duplicate & changed-range reuse via `#22` verified ranges, stale-base rejection, peer and path isolation, and ship/defer decision. Available in Rust and the CLI with no wire change (§9.6). Off by default because the same sender can infer whether its earlier file is present. Turning it on by default, or a hint on the wire, waits for `#34` to measure round trips on slow links. [Results](benchmarks/content-reuse.md). |
| ~~`#39`~~ | ~~Send only changed ranges~~ | — | Closed | Merged into `#38`. |
| `#52` | Measure cold and warm time to first byte | `#8`, `#12` | Post-v2 · Agent | 30 trials each, fresh peers vs. a kept connection, 1 KiB and 1 MiB: discovery, connection, first byte and receipt with monotonic timestamps; median/p95, timeouts and failures apart. [Results](benchmarks/ttfb.md). |
| `#53` | Catch transfer performance regressions in CI | `#34`, `#52` | Post-v2 · Agent | Each pull request against its base on one runner: base, candidate, base again; small-file p95 startup and sustained bytes per second; tolerances from loopback control runs until `#34`; noisy and incomplete runs apart. [How](benchmarks/perf.md). |

## Developer adoption (`#6`)

| Issue | Ticket | Blocked by | Track / Gate | Outcome |
|---|---|---|---|---|
| `#48` | Upgrade CLI, agent skills and redacted diagnostics for v2 | `#9`, `#14`, `#15`, `#16`, `#17`, `#23`, `#28` | v2.0 · Agent | Upgrade `peerdrop-cli`, ship both `peerdrop` (CLI) and `implement-peerdrop` (builder) skills + `llms.txt` & short `AGENTS.md` router (≤32 KiB), add allowlist-only diagnostic export (`peerdrop doctor`), and pass agent trials with zero agent secret reads. |
| `#40` | Install outside the repository | `#8`, `#17`, `#48` | v2.0 · Agent | Checksummed prebuilt CLI archives (Windows/Linux/macOS) and standalone external Rust consumer test outside this workspace. |
| `#41` | Verify registry packaging | `#40` | v2.0 · Human review | Remove `[patch.crates-io]` `swarm-discovery` blocker, verify clean-room `cargo package` across OSes (including Windows mDNS), and document release order. |
| `#42` | Build a non-Rust app integration | `#8`, `#9`, `#10`, `#48` | v2.0 · Agent | Prove third-party implementability via a fresh AI agent build trial (using only `llms.txt`, `peerdrop-v2.md`, `implement-peerdrop` skill, and `#10` Verification Kit) producing a clean-room client exchanging bidirectionally with **both** Rust and Python; record calls/tokens/stalls and sharpen spec wherever it stalls. |
| `#43` | Publish governance, diagnostics and compatibility results | `#10`, `#42`, `#48` | v2.0 · Agent | Extension RFC process, `SECURITY.md`, versioning policy, allowlist diagnostic bug-report guide, and reproducible `#10` compatibility reports. |

## Release (`#7`)

| Issue | Ticket | Blocked by | Track / Gate | Outcome |
|---|---|---|---|---|
| `#44` | Validate the candidate | `#10`, `#11`, `#12`, `#14`, `#15`, `#16`, `#17`, `#22`, `#23`, `#24`, `#25`, `#26`, `#27`, `#28`, `#31`, `#34`, `#40`, `#41`, `#42`, `#47`, `#48` | v2.0 · Hardware, Human review | Run bounded v2.0 test matrix (explicitly excluding untested platforms like iOS if absent), triage two independent AI security reviews (tokens, Bao, containment/quarantine, redaction; done 27 December 2026; spoken codes and pairing stay off until a last review by several AI models, `#169`), and verify zero post-v2 leaks into stable claims. |
| `#45` | Publish the stable contract | `#43`, `#44` | v2.0 · Human review | Freeze `peerdrop-v2.md`, hex/JSON fixtures, prebuilt binaries, crates.io packages, support matrix, and migration notes; unblock [Waft #634](https://github.com/Today20092/waft/issues/634). |
| `#277` | Test on more devices | – | Post-v2 · Hardware | Two Android phones together, a phone hotspot with no router, the release version on a phone, a fair speed comparison of direct Wi-Fi and a VPN, and Waft before and after version 2. |
