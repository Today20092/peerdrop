# PeerDrop cross-app transfer specification · working draft (v2)

## Problem Statement

I want to send a file or folder from an editor, CLI, browser, or AI agent to a phone or computer running a different app. I should be able to choose the recipient, enforce whether my files travel directly or through a relay, pause or survive dropped networks and app restarts, and trust every saved byte. Neither person should need to install the other's app or join a central service.

## Solution

Design **PeerDrop v2** (`/peerdrop/2`, `peerdrop://v2/...`) as a clean, lean, open file-transfer standard over **iroh**. Because Waft will upgrade directly to v2 ([Waft #634](https://github.com/Today20092/waft/issues/634)), v2 drops legacy workarounds and ships:

- **One tiny mandatory baseline** (one verified file, accept/decline/cancel, whole-file BLAKE3 check, truthful per-item outcomes) so any third-party app can implement it quickly.
- **Seven core negotiated capabilities** (`multi_transfer`, `pause`, `bao_ranges`, `paged_manifest`, `token`, `fetch`, `delivery`) specified in one authoritative wire document ([peerdrop-v2.md](protocol/peerdrop-v2.md)).
- **Security extensions that stay off until several AI models have reviewed them, as every experiment with cryptography or a new way to get access does** (one shared SPAKE2/RFC 9382 construction for short codes and pairing) and a **post-v2.0 experimental track** (WebRTC, routerless mobile discovery, previews, exec/symlinks, compression, batching, content reuse) that never blocks the v2.0 release.

Normative wire fields, byte layouts, and numeric ceilings live **only** in [peerdrop-v2.md](protocol/peerdrop-v2.md). Schedule and dependencies live in [roadmap.md](roadmap.md).

## User Stories

1. As a person sending a photo, I want to choose a nearby app once even if it advertises several services, so that I avoid sending twice.
2. As a recipient, I want to see the verified peer separately from untrusted app labels—with a matching visual fingerprint across apps—so that I know what I am approving.
3. As a traveller, I want to use a compact QR code, address, hostname, or nearby discovery without public infrastructure, so that I can share on an isolated network.
4. As a remote sender, I want to read out a short one-use code, so that we can connect securely without exchanging a long link.
5. As a returning recipient, I want to pair once and revoke later, so that I control repeat access without automatically exposing folders.
6. As a link owner, I want to limit a grant by direction, destination, peer, expiry, uses, and total bytes, so that I can safely delegate one task.
7. As a browser user, I want to open an invitation without installing software and get honest progress and save status, so that I know what actually completed.
8. As a privacy-conscious user, I want to choose automatic, direct-only, local-only, or private-only before dialing—and have both peers enforce the exact intersection—so that private traffic never leaks.
9. As an operator, I want to configure private relays and private address lookup (disabling public n0 servers completely), so that transfers and peer IDs stay inside policy.
10. As a person on a train, I want to pause, switch networks, and restart both apps, so that I keep verified progress without losing partials.
11. As a phone owner, I want my app to pause cleanly on backgrounding and recover after OS termination, so that a large transfer finishes over several sessions.
12. As a recipient with limited disk, I want accurate space checks (including sparse partials and proof data) and selective accept, so that transfers never exhaust disk near completion.
13. As a photographer, I want to send a 25,000–250,000 item folder with empty directories and timestamps without hitting frame limits, so that I can reconstruct an album.
14. As a cross-platform recipient, I want conflicting names (case, Unicode normalization, reserved names, long paths) handled safely without leaking my existing filenames or skipping OS quarantine, so that my files and system stay safe.
15. As a data producer, I want to stream an unknown length in one pass, so that I can send without staging a copy.
16. As a sender, I want to pause or cancel selected items and send follow-up offers over one persistent connection, so that remaining work finishes cleanly without re-punching NAT.
17. As a sender, I want to check a lost final receipt (even for paged trees), so that I can distinguish saved, received, paused, and unconfirmed deliveries without making duplicate copies.
18. As a person with poor connectivity or a 50 GB file, I want verified BLAKE3/Bao ranges so that only damaged or missing ranges cross the network again.
19. As an AI agent or script author, I want a self-describing JSON CLI, a synced agent skill, safe secret-file handling, and allowlist-redacted diagnostic traces, so that automated transfers are reliable and never leak secrets.
20. As a developer or AI coding agent, I want a tiny baseline, one machine-readable protocol schema, a short `llms.txt` + `AGENTS.md` router, an `implement-peerdrop` skill, and a one-command offline Verification Kit with actionable errors, so that any LLM can build PeerDrop into a new app accurately on the first try.

## Product & Architectural Decisions

- **Clean standalone v2.0 contract (built for AI agents too):** Keep the wire rules independent of language, UI, and storage over the shared iroh `/peerdrop/2` binding. Publish a standalone baseline specification, a single machine-readable JSON Schema catalog, and exact hex/JSON conformance vectors before downstream implementation begins (`#46`). Ship an offline Verification Kit with actionable agent-readable errors (`#10`), both `peerdrop` (use) and `implement-peerdrop` (build) skills plus `llms.txt` / `AGENTS.md` routers (`#48`), and prove third-party implementability via a fresh agent build trial (`#42`).
- **Lean v2.0 surface:** Keep only 7 core negotiated capabilities in v2.0. Send short text as an ordinary small UTF-8 file. Fold parallel ranges into `bao_ranges` + concurrency limits. Replace custom follow-up wire links with independent offers over `multi_transfer`. Move speculative optimizations and optional metadata/previews to the `post-v2` experimental track so they cannot block v2.0 release.
- **Security by construction:** Enforce local route policy before endpoint binding and dialing; enforce `direct_only` at the transport layer (not via late callbacks); require fail-closed behavior whenever required authorization or policy is absent (no silent token downgrade); omit identifying labels on both sides during unauthenticated rendezvous/pairing; share one RFC 9382 SPAKE2 exchange across short codes and pairing; use fresh per-operation token proofs in persistent sessions; enforce TOCTOU-safe filesystem containment and pre-publication OS quarantine; protect all secret-bearing files on Windows and Unix; and export only allowlisted fields in diagnostic traces.
- **Honest recovery & receipts:** Persist private commit intentions before publication so startup reconciliation proves saved items or truthfully returns `unknown`. Separate network retransmissions from local disk verification reads. Budget Bao outboards accurately (~0.39% / ~195 MB per 50 GB) and subtract only verified extents (never sparse logical file length). Use explicit paged receipts bound to a canonical `snapshot_blake3` (never `default_status: "saved"`).

## Testing Decisions

Test through two independent apps (Rust CLI/SDK and Python) in both directions, plus a clean-room third-party client outside this workspace. Keep deterministic JSON conversations and exact wire/hex fixtures for every rule, including malformed input, downgrade attempts, and failure modes.

Run loopback fault injection separately from real desktop-to-desktop, physical mobile, and browser checks. Test at real scale (50 GB recovery state, 25k and 250k item metadata runs, concurrent transfers). Interrupt before acceptance, mid-file, between manifest pages, after verification, and around commit/journal boundaries. Corrupt stored ranges, mutate sources (including same-length edits), swap directories mid-transfer, fill the disk, revoke grants, and migrate networks. Publish unsupported cases and failures alongside passes.

## Out of Scope

Continuous folder synchronization, public swarming, cloud storage, social identity, and Waft-specific contact or History policy remain application features. [Holding on a chosen device](protocol/extensions/x-peerdrop-hold.md) is a separate post-v2 experiment. No mandatory Pear, Reticulum, or WebRTC runtime. No production claims from loopback measurements.

## Further Notes

Stable v2.0 release (`#44`, `#45`) requires the frozen normative specification, passing conformance matrix across supported platforms (with unsupported platforms explicitly excluded), two independent security reviews by different AI models, packaged CLI/SDK releases, and rollback/migration notes. Post-v2.0 experiments (`post-v2`) ship only when measurements, independent implementations, and negative fixtures earn promotion. Keep [Waft adoption](https://github.com/Today20092/waft/issues/634) gated on [PeerDrop #45](https://github.com/Today20092/peerdrop/issues/45).
