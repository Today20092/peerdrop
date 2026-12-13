# PeerDrop v2 work map

The [draft](draft.md) describes the intended user experience, and the [v2 architecture contract](protocol/v2-architecture.md) specifies the shared `/peerdrop/2` wire rules. Waft will upgrade directly to v2 ([Waft #634](https://github.com/Today20092/waft/issues/634)); the frozen [v1 rules](protocol/peerdrop-v1.md) remain archived as reference.

Each heading below is a GitHub tracking parent (`#1`–`#7`), and each row uses its real GitHub issue number (`#8`–`#48`). A dash (`–`) means work can start immediately. Tickets marked **Hardware** or **Human review** need physical devices, real WAN networks, external review, or release sign-off in addition to automated tests.

For every wire change, publish the exact rule, positive and negative JSON fixtures, minimal-peer fallback, and a live exchange between two independent programs (Rust + Python).

## Compatibility (`#1`)

| Issue | Ticket | Blocked by | Gate | Demonstration |
|---|---|---|---|---|
| `#46` | Define the PeerDrop v2 wire and extension contract | – | Agent | Freeze the `/peerdrop/2` wire schema, `hello` limits & `route_policy`, SAS formula, `pause`, `PDD2`, paged receipts, and v2 fixture generators. |
| `#8` | Run a minimal cross-app transfer | `#46` | Agent | Prove minimal `/peerdrop/2` iroh sender and receiver exchange, decline, cancel, and `PDD2` single-pass BLAKE3 verification in Rust and Python. |
| `#9` | Negotiate identity, features, limits and route policy | `#8` | Agent | Separate `peer_id` from app labels, compute standardized SAS/fingerprint, intersect capabilities, `limits` and `route_policy`, and fail closed on missing requirements. |
| `#10` | Publish profile checks | `#9` | Agent | Produce versioned machine-readable role reports (`minimal`, `full`, `browser`, `agent-cli`), negative cases, and offline self-certification. |
| `#11` | Open a universal invitation | `#9` | Agent | Round-trip `peerdrop://v2/...` links (`a=`, `r=`, `h=` hostname hints), ≤250 B QR payloads, app chooser, and HTTPS wrappers that strip URL fragments immediately. |

## Connection (`#2`)

| Issue | Ticket | Blocked by | Gate | Demonstration |
|---|---|---|---|---|
| `#12` | Find nearby peers offline | `#8` | Agent | Deduplicate mDNS across IPv4/IPv6/VPN, fix LAN vs. VPN/Tailscale/ULA locality, enforce Sybil/prompt-flood caps, and test manual/hotspot fallback. |
| `#13` | Enforce route policy | `#9` | Agent | Enforce negotiated `auto`, `direct_only`, `local_only`, and `private_only` intersection on path changes with `pause(reason="route_policy")` and independent traffic capture. |
| `#14` | Choose private relays and address lookup | `#13` | Agent | Configure private relays, private pkarr/DNS lookup, DHT toggle, and `h=` hints while completely disabling public n0 relays and `dns.iroh.link`. |
| `#15` | Exchange by spoken code | `#9` | Agent | Expiring one-use serverless PAKE rendezvous with global (cross-`peer_id`) 1–3 guess lockout, slot-squatting defense, SAS check, expiry, and replay tests. |
| `#16` | Pair and forget two apps | `#9` | Agent | Verify keys via QR/PAKE + standardized SAS, reconnect privately, fail closed on key changes, withdraw trust, and keep pairing separate from folder access. |
| `#17` | Restrict a grant to one peer and quota | `#9` | Agent | Pre-bound and TOFU peer-bound tokens, `max_total_bytes` & item-kind quotas, live-vs-snapshot pull rules, Windows ACL/keychain secrets, and non-leaking errors. |
| `#47` | Support persistent multi-transfer connections | `#9` | Agent | Run sequential and bidirectional transfers over one authenticated QUIC connection without re-punching NAT; prove minimal-peer fallback. |
| `#18` | Test direct browser feasibility | `#13` | Agent | Compare authenticated WebRTC data channels with iroh WASM relay transfer and record compatibility, setup cost, and ship/defer decision. |
| `#19` | Test discovery without a router | `#12` | Hardware | Prove an offline mobile path (Wi-Fi Direct / BLE / MultipeerConnectivity) or document platform barriers and hotspot fallback. |

## Recovery (`#3`)

| Issue | Ticket | Blocked by | Gate | Demonstration |
|---|---|---|---|---|
| `#20` | Build a recovery benchmark | `#8` | Agent | Cut transfers at reproducible offsets, restart sender/receiver/both, and record disk rereads separately from wire bytes, duplicates, and final hashes. |
| `#21` | Resume across desktop restarts | `#20` | Agent | Recover durable atomic checkpoints after process death, detect source mutations (including same-length edits), and expire abandoned state. |
| `#22` | Verify and repair ranges | `#9`, `#20` | Agent | Implement `PDD2` BLAKE3/Bao verified ranges (`chunk_log=4`), hybrid attempt-1 outboard caching, multi-stream parallel ranges for large files, and single-block corruption repair. |
| `#23` | Pause, cancel and retry selected items | `#9`, `#21` | Agent | Wire-level `pause` (preserving partials) vs. `cancel` (deleting cancelled partials), per-item controls, structured `progress` heartbeats, and selective retry. |
| `#24` | Recover a lost final receipt | `#8` | Agent | Port read-only `delivery_check`/`delivery_status` (including paged receipts) to v2, proving crash-after-save recovery with zero duplicate copies. |
| `#25` | Survive a network change | `#13`, `#21`, `#23` | Agent | Migrate across interfaces (Wi-Fi/Ethernet/VPN), resume on approved paths, and emit `pause(reason="route_policy")` when policy would be violated. |
| `#26` | Restore mobile transfers | `#21`, `#23` | Hardware | Signal `pause(reason="backgrounded")` on OS suspension and recover after Android/iOS process death, permission loss, and quota limits on physical phones. |
| `#27` | Recover browser downloads | `#20`, `#22` | Agent | Test OPFS / File System Access durable partials and tab reloads with truthful `"received"` vs. `"saved"` reporting and clean restart fallback. |

## Trees and controls (`#4`)

| Issue | Ticket | Blocked by | Gate | Demonstration |
|---|---|---|---|---|
| `#28` | Transfer a very large tree | `#9` | Agent | Page bounded snapshots above 10,000 entries (tested at 25,000+) with upfront total count/bytes, empty dirs, between-page resume, and paged `accept`/`complete`/`delivery_status`. |
| `#29` | Resolve naming conflicts safely | `#8`, `#9` | Agent | Fix sender-side `source.rs` collisions, add Unicode NFC/NFD folding, total Windows 260-char path checks, file-vs-dir prefix rejection, privacy-safe `disposition` enum, and OS Quarantine/MotW. |
| `#30` | Preserve optional metadata | `#9`, `#29` | Agent | Round-trip timestamps, separate opt-in executable bits and relative non-escaping symlinks, skip/reject special files and symlink loops, and honor token metadata limits. |
| `#31` | Stream with limited storage | `#8` | Agent | Cross-transfer per-drive space reservations, upfront paged-tree budgets, unknown-length bounded streams, zero-byte edge cases, and crash-safe cleanup. |
| `#32` | Request and preview selected files | `#9` | Agent | Selective `fetch` over authorized shares, out-of-band opt-in raster previews (JPEG/PNG/WebP only, ≤32 KiB, strictly rejecting SVG/HTML), and bounded decoding. |
| `#33` | Extend a running delivery | `#9`, `#23`, `#47` | Agent | Add items via linked follow-up offers on a persistent connection with separate consent, per-item progress/waiting/paused status, and accurate outcomes. |

## Performance (`#5`)

| Issue | Ticket | Blocked by | Gate | Demonstration |
|---|---|---|---|---|
| `#34` | Measure direct transfer performance | `#8`, `#22` | Hardware | Reproducible LAN, WAN, slow/lossy link, and relay benchmarks for single huge files (1-stream vs. parallel ranges) and 10k-file trees; separate direct vs. relay reporting. |
| `#35` | Batch small files and disk syncs | `#34` | Agent | Measure bounded `PDD2` small-file wire batches paired with batched `fsync` + directory sync against independent streams while preserving per-item outcomes on failure. |
| `#36` | Adapt concurrency, scheduling and rate limits | `#34` | Agent | Bounded adaptive concurrency on fast vs. lossy links, optional bandwidth cap (`--max-rate` / SDK budget) without QUIC timeouts, and receiver-ordered priority scheduling. |
| `#37` | Evaluate bounded compression | `#34` | Agent | Per-item zstd compression (never across batched items) with entropy skip, strict output/memory caps, and ship/defer decision. |
| `#38` | Reuse authorized content | `#22`, `#34` | Agent | Exact duplicate reuse strictly scoped to the same authorized target folder / peer delivery history (never global disk), verified by BLAKE3, with ship/defer decision. |
| `#39` | Send only changed ranges | `#22`, `#34` | Agent | Block/range delta transfer against authorized bases, stale-base rejection, safe fallback, and ship/defer decision. |

## Developer adoption (`#6`)

| Issue | Ticket | Blocked by | Gate | Demonstration |
|---|---|---|---|---|
| `#48` | Upgrade CLI, agent skill and redacted diagnostics for v2 | `#9`, `#14`, `#23` | Agent | Expose v2 flags/commands in `peerdrop-cli`, update `describe` & `SKILL.md`, add auto-redacted JSONL diagnostic traces (`peerdrop doctor`), and pass agent trials with zero leaked secrets. |
| `#40` | Install outside the repository | `#8`, `#48` | Agent | Ship checksummed CLI archives for Windows, Linux, and macOS and prove a standalone Rust consumer outside this workspace. |
| `#41` | Verify registry packaging | `#40` | Human review | Resolve vendored `swarm-discovery` patch for crates.io, verify clean-room `cargo package` on all OSes, and document release order. |
| `#42` | Build a non-Rust app integration | `#8`, `#9` | Agent | Build a clean-room third-party client outside this workspace and evaluate JS/WASM, Python, Kotlin, Swift, C#, Go, and C ABI (UniFFI) binding routes. |
| `#43` | Publish governance, diagnostics and compatibility results | `#10`, `#48` | Agent | Document extension RFC process, vulnerability disclosure, versioning policy, redacted diagnostic bug-report guide, reproducible badges, and public compatibility directory. |

## Release (`#7`)

| Issue | Ticket | Blocked by | Gate | Demonstration |
|---|---|---|---|---|
| `#44` | Validate the candidate | `#10`, `#11`, `#14`, `#15`, `#16`, `#17`, `#18`, `#19`, `#22`, `#23`, `#24`, `#25`, `#26`, `#27`, `#28`, `#30`, `#31`, `#32`, `#33`, `#35`, `#36`, `#37`, `#38`, `#39`, `#40`, `#41`, `#42`, `#47`, `#48` | Hardware, Human review | Run full cross-implementation and physical-device matrix, complete external security review, and record explicit ship/defer decisions for every experimental feature. |
| `#45` | Publish the stable contract | `#43`, `#44` | Human review | Freeze normative PeerDrop v2 spec, fixtures, packages, support matrix, and migration notes; unblock [Waft #634](https://github.com/Today20092/waft/issues/634). |
