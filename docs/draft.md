# PeerDrop cross-app transfer specification · working draft (v2)

## Problem Statement

I want to send a file or folder from an editor, CLI, browser, or AI agent to a phone or computer running a completely different app. I should be able to choose the recipient, know whether my files travel directly or through a relay, pause or survive dropped networks and app restarts, and trust every saved byte. Neither person should need to install the other's app or join a central service. Today, v1 proves the basic message model, but lacks a shared wire contract for verified range recovery, pausing, persistent sessions, large paged trees, spoken codes, pairing, private lookup, and cross-platform filesystem hardening.

## Solution

Design **PeerDrop v2** (`/peerdrop/2`, `peerdrop://v2/...`) as a clean, comprehensive, open file-transfer standard over **iroh**. Because Waft will upgrade directly to v2 ([Waft #634](https://github.com/Today20092/waft/issues/634)), v2 makes clean protocol choices without legacy workarounds, while keeping the frozen [v1 rules](protocol/peerdrop-v1.md) archived as reference.

Keep a minimal send-only or receive-only client tiny and easy to build, while publishing testable profiles and an exact [v2 Wire & Extension Architecture Contract](protocol/v2-architecture.md) for full native apps, browsers, CLIs, and AI agents. Any developer can implement the spec, run offline conformance checks, and publish results without joining a service.

## User Stories

1. As a person sending a photo, I want to choose a nearby app once even if it advertises several services, so that I avoid sending twice.
2. As a recipient, I want to see the application and verified peer separately—with a matching short visual fingerprint across apps—so that I know what I am approving.
3. As a traveller, I want to use a compact QR code, address, hostname, or nearby discovery without public infrastructure, so that I can share on an isolated network.
4. As a remote sender, I want to read out a short one-use code, so that we can connect securely without exchanging a long link.
5. As a returning recipient, I want to pair once and revoke later, so that I control repeat access.
6. As a link owner, I want to limit a grant by direction, destination, peer, expiry, uses, total bytes, and allowed item types, so that I can safely delegate one task.
7. As a browser user, I want to open the same invitation as a native app without leaking secrets in browser history, so that I can receive without installing software.
8. As a privacy-conscious sender, I want to choose automatic, direct-only, local-only, or private-only and have both peers enforce the strictest intersection across reconnects, so that my restrictions never silently downgrade.
9. As an operator, I want to select approved private relays and private address lookup (disabling public relays and DNS lookup), so that transfers and peer IDs stay inside policy.
10. As a person on a train, I want to pause, switch networks, and restart both apps, so that I keep verified progress without losing partials.
11. As a phone owner, I want my app to signal backgrounding and recover after the OS terminates it, so that a large transfer finishes over several sessions.
12. As a recipient with limited disk, I want to see total required space upfront (even for huge trees) and accept selected items, so that I avoid partial writes.
13. As a photographer, I want to send a 50,000-file tree with empty folders and timestamps without hitting message size limits, so that I can reconstruct an album.
14. As a cross-platform recipient, I want conflicting names (case, Unicode normalization, reserved names, long total paths) resolved safely without overwriting originals or leaking my local paths, so that my files survive intact.
15. As a developer, I want to send scripts and links with explicit permission—and have untrusted downloads quarantined by the OS—so that dangerous metadata is never silently applied.
16. As a data producer, I want to stream an unknown length in one pass, so that I can send without staging a copy.
17. As a sender, I want to pause, cancel, or retry one file, extend a running session with new items, and run multiple transfers over one connection, so that the remaining work finishes smoothly without re-punching NAT.
18. As a recipient, I want to request selected files and opt into bounded, safe raster previews, so that I can choose before downloading.
19. As a sender, I want to check a lost final reply (even for paged trees), so that I can distinguish saved, received, paused, partial, and unconfirmed deliveries.
20. As a person with poor connectivity—or moving a single multi-gigabyte file—I want verified BLAKE3/Bao ranges (and parallel range streams) so that I transfer only missing or damaged blocks at full link speed.
21. As a person on a metered or shared connection, I want optional bandwidth throttling and smart item ordering, so that one huge video does not starve small files or saturate my link.
22. As an AI agent or script author, I want a self-describing JSON CLI, a synced agent skill, safe secret-file handling, and redacted diagnostic traces, so that automated transfers are reliable and never leak secrets.
23. As a developer, I want to implement either role, negotiate exact limits, and use a standalone SDK/CLI or non-Rust binding without Waft, so that I can ship independently.
24. As a maintainer and implementer, I want offline fixtures, live cross-language tests, governance rules, and reproducible profile reports, so that the ecosystem grows without fragmenting.

## Implementation Decisions

### Common contract

- Preserve the separation in [ADR 0019](https://github.com/Today20092/waft/blob/main/docs/adr/0019-open-transfer-protocol.md) and define the single authoritative [v2 Wire & Extension Architecture Contract](protocol/v2-architecture.md) before parallel wire implementation starts. All certified cross-app profiles implement the common iroh `/peerdrop/2` binding for their role. Keep wire rules independent of language and storage. Never require a Waft account, key service, blob store, or release cycle.
- Publish a profile matrix by role (`minimal-sender`, `minimal-receiver`, `full-peer`, `browser-peer`, `agent-cli`), binding, protocol major, and platform. A minimal sender and receiver must exchange one verified file, accept or refuse, cancel, and report per-item outcomes. A full native peer handles both directions, persistent multi-transfer sessions, discovery, paged trees, token grants, durable retries, verified range recovery, pause/resume, and delivery checks. Browsers declare actual persistence and path support honestly.
- Start every v2 session with `hello` → `hello` (keeping `probe` standalone). Treat labels as untrusted text. Identify the authenticated `peer_id` separately from app, installation, and person, and define one deterministic visual fingerprint / 6-digit SAS derivation across apps. Negotiate only shared capabilities, the `min` of applicable limits (`bytes`, `items`, `streams`, `text`, `path`, `preview`, `chunk_log`), and the strictest `route_policy` intersection. Fail closed when required semantics cannot be met. Never downgrade authorization, confidentiality, or route policy.
- Specify canonical `peerdrop://v2/...` links, compact QR payloads (≤250-byte target with prioritized address hints), optional DNS hostname hints (`h=`), app chooser behaviour, and safe HTTPS wrappers that strip URL fragments immediately on load. Keep secrets out of CLI flags, logs, telemetry, and preview fetches.

### Connection, security and consent

- Support nearby mDNS, direct address, hostname hint, QR, link, private discovery/lookup, previously paired devices, and short codes. Exercise IPv4, IPv6 (including link-local scope), multiple interfaces, VPNs/Tailscale, denied permissions, no internet, and a local hotspot. Fix LAN vs. VPN locality so corporate VPNs and Tailscale ULA ranges are never misclassified as local LAN.
- Support persistent multi-transfer connections: one authenticated QUIC connection runs one session `hello` and can carry multiple sequential or bidirectional control streams without re-establishing NAT traversal.
- Authenticate the intended endpoint when redeeming a short code. Specify a reviewed PAKE (SPAKE2/CPace), rendezvous lifecycle, **global (cross-`peer_id`) 1–3 guess lockout** that burns/rotates the slot, slot-squatting defense, expiration, and replay handling before enabling it. Separate one-time exchange from explicit mutual trust. Define key change, lost-device recovery, revocation, and simultaneous first use. Pairing alone grants no folder access.
- Enforce `auto`, `direct_only`, `local_only`, and `private_only` as the negotiated intersection of both peers on every path change, pausing cleanly (`pause(reason="route_policy")`) instead of silently downgrading or deleting partials. Allow configuring both private relays and private/disabled address lookup (blocking public n0 relays and `dns.iroh.link`). Verify with independent traffic capture.
- Harden anti-abuse and at-rest security: global unauthenticated handshake and user-prompt caps (Sybil defense), pre-bound and TOFU peer-bound tokens with optional total byte and item-kind quotas, live-vs-snapshot pull token rules, OS keychain or strict per-user ACLs on Unix **and** Windows, and OS Quarantine / Mark-of-the-Web tagging for untrusted native downloads.

### Recovery and delivery

- Keep a stable `delivery_id` per recipient across attempts. Bind partial state to authenticated parties, item, content identity, and grant. Persist verified ranges atomically with bounded retention. Revalidate disk contents before trusting a checkpoint. Never mix revisions or expose a partial as complete. Define behaviour on expiry, revocation, quota loss, source change (including same-length edits), cancellation, and crash cleanup.
- Use `PDD2` to unify single-pass streaming (`mode = 0`, constant memory, unknown-length pipes) and BLAKE3/Bao verified range streaming (`mode = 1`, `chunk_log = 4` = 16 KiB chunk groups) under the same 32-byte BLAKE3 root digest. Support hybrid attempt-1 outboard caching for seekable files, sparse/out-of-order range requests, single-block corruption repair without full-file rereads, and **multi-stream parallel ranges** so single large files are not capped by the 2 MiB per-stream QUIC receive window.
- Separate wire-level `pause` (preserves partials; reasons: `user_paused`, `route_policy`, `backgrounded`, `network_changing`, `storage_pressure`) from `cancel` (deletes cancelled partials). Support per-item pause/cancel/retry, structured per-item `progress` heartbeats (`phase`, `bytes_verified`) during long hashing/verification steps, and read-only `delivery_check` (including paged/summarized receipts). Browsers only claim what they can prove (`"received"` vs `"saved"`).

### Trees, controls, performance and adoption

- Give paged manifests upfront total item count + total bytes (single consent prompt and disk reservation), stable snapshot digest, deterministic item IDs, empty directories, interruption recovery between pages, **and paged/summarized `accept`, `complete`, and `delivery_status`** so large trees (>10,000 items) never exceed the 2 MiB control frame limit.
- Send raw valid POSIX relative paths on the wire (fixing sender-side renaming collisions). On the receiver, preserve originals across case, Unicode NFC/NFD normalization, Windows reserved names, file-vs-directory prefix collisions, and total OS path-length ceilings (including Windows 260-char paths). Default to safe rename or skip, require explicit replacement, use atomic commit, and report a privacy-safe `disposition` (`created`, `renamed`, `replaced`, `skipped_exists`) without leaking local paths. Preserve safe timestamps; require separate opt-in for executable bits and relative non-escaping symlinks; skip/reject special files and symlink loops on senders.
- Define selective fetch, out-of-band opt-in previews (strict byte cap and raster-only JPEG/PNG/WebP allowlist—never SVG/HTML), linked follow-up offers to extend a running session, and cross-transfer space reservations.
- Measure small-file batching (both wire batching and batched `fsync` + directory sync), adaptive concurrency, optional bandwidth throttling (`--max-rate` / SDK budget), receiver-ordered scheduling priority, bounded per-item compression (never across items), and strictly scoped deduplication/delta (same authorized target/peer scope only, never a global disk oracle). Measure first byte, goodput, completion time, wire bytes, verified bytes reused, disk I/O, CPU, and peak memory on identical inputs; report direct and relay results separately.
- Ship an agent-ready CLI (`peerdrop`), self-describing JSON schema, synced `SKILL.md`, standardized redacted protocol diagnostic traces, prebuilt cross-OS binaries, clean crates.io packaging, and non-Rust bindings/integration guidance.

## Testing Decisions

Test through the public behaviour of two independent apps: pair the Rust CLI/SDK with the Python implementation in both directions, plus a third clean-room program outside this workspace. Keep deterministic JSON conversations and exact wire fixtures for every rule, including refusal, malformed input, and policy failure. A shared library in two shells counts as one implementation.

Run loopback fault injection separately from real desktop-to-desktop, physical mobile, and browser checks. Interrupt before acceptance, mid-file, between manifest pages, after verification, and after save before receipt. Restart either side and both. Corrupt one stored Bao range, mutate the source, fill the disk, revoke access, throttle bandwidth, and migrate networks. Assert byte equality, one final copy, truthful results, zero leaked secrets, and bounded resource use. Publish failures and unsupported cases alongside passes.

## Out of Scope

Continuous folder synchronization, public swarming, cloud storage, offline holding relays, social identity, and Waft-specific contact or History policy remain application features. No mandatory Pear, Reticulum, or WebRTC runtime. No production claims from loopback measurements.

## Further Notes

A stable v2 release needs a frozen normative wire document and fixtures, independently reproduced transfers, a profile-specific public report, external security review, versioned packages, and rollback/migration notes. Every experimental feature must ship, be explicitly deferred with evidence, or be removed from the stable claim. Keep [Waft adoption](https://github.com/Today20092/waft/issues/634) gated on stable v2 release ([PeerDrop #45](https://github.com/Today20092/peerdrop/issues/45)). See [research](research.md), [v2 architecture contract](protocol/v2-architecture.md), and the [work map](roadmap.md).
