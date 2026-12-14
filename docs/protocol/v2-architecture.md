# PeerDrop v2 — Wire & Extension Architecture Contract (Working Draft)

- **Status:** Pre-freeze working architecture contract. Ticket `#46` will turn this into the complete, standalone normative specification `docs/protocol/peerdrop-v2.md` (with exact schemas, state machines, and hex fixtures so no implementer ever needs to read v1).
- **Wire ALPN (iroh binding):** `/peerdrop/2`
- **URI Scheme:** `peerdrop://v2/<endpoint_id>`
- **Protocol Major:** `2`
- **Single Source of Truth:** Normative wire values, field names, byte layouts, and limits live **only** in the wire specification (`v2-architecture.md` → `peerdrop-v2.md`). Product goals live in [draft.md](../draft.md); ticket order lives in [roadmap.md](../roadmap.md).
- **v1 Relationship:** Waft will upgrade directly to v2 ([Waft #634](https://github.com/Today20092/waft/issues/634)). Frozen [v1](peerdrop-v1.md) stays archived as reference only.

---

## 1. Core Design & Lean Capability Scope

PeerDrop v2 has **one tiny mandatory baseline** (send or receive a verified file, accept/decline/cancel, whole-file BLAKE3 check, per-item outcomes) and **seven core v2.0 capabilities**. Speculative optimizations and platform experiments live in a separate **`x-*` experimental namespace** and do **not** block v2.0 release.

### 1.1 Core v2.0 Capability Registry (7 capabilities)

| Capability | Governs |
|---|---|
| `multi_transfer` | Multiple sequential or concurrent bidirectional control streams over one authenticated QUIC connection |
| `pause` | Wire-level `pause` (preserving partials) and bounded per-item `pause`/`cancel` (`item_ids`); resume uses a fresh attempt on the same `delivery_id` |
| `bao_ranges` | `PDD2` `mode = 1` BLAKE3/Bao verified range streaming (fixed `chunk_log = 4`, 16 KiB chunk groups), sparse repair, and concurrent range streams bounded by `max_concurrent_streams` |
| `paged_manifest` | Multi-page `offer` / `manifest_ack` / `accept` / `complete` / `delivery_status` above `max_items_per_page` |
| `token` | Capability tokens (`pdt_...`), per-operation fresh proofs, peer-binding, and crash-safe byte/use quotas |
| `fetch` | Receiver-initiated pull transfers (`fetch` → `offer`) |
| `delivery` | Read-only `delivery_check` / `delivery_status` receipt recovery (including paged receipts) |

### 1.2 Reviewed Security Extensions & Post-v2.0 Experiments (`x-*`)

- **Reviewed security extensions** (disabled by default until external cryptographic review passes):
  - `x-short-code` / `x-pake-pair`: One shared **SPAKE2 (RFC 9382 over Ed25519)** authentication exchange (`#15`), reused by explicit trust persistence (`#16`). Never uses raw SPAKE2 intermediate `K` directly; derives confirmation and SAS keys strictly per RFC 9382 §3.3.
- **Post-v2.0 experimental namespace** (promoted only after benchmarks + independent implementation + negative fixtures; do **not** block v2.0):
  - `x-preview` (out-of-band raster previews with strict pixel/memory caps, `#32`)
  - `x-exec-mode`, `x-symlink` (opt-in POSIX exec bit / relative symlinks, `#30`)
  - `x-small-batch` (wire batching, only if grouped disk `fsync` leaves material stream overhead, `#35`)
  - `x-compress-zstd` (per-item bounded zstd, `#37`)
  - `x-content-reuse` (authorized-scope duplicate & changed-range reuse over `bao_ranges`, `#38`)
- **Explicitly removed from v2.0:** Inline `text` items (send short text as an ordinary small UTF-8 file so no content leaks before `accept` and no special-case quota/retry rules exist), separate `parallel_ranges` flag (folded into `bao_ranges` + `max_concurrent_streams`), separate wire `resume` / `pause_item` / `cancel_item` messages, and `parent_delivery_id` wire links (independent offers on `multi_transfer` already cover follow-up adds).

---

## 2. Session Lifecycle, Handshake (`hello`) & Negotiation

### 2.1 Stream Opening & Closing Rules

1. **Standalone `probe` (LAN discovery only):** Initiator opens one bidi stream, sends `probe` without `hello`, reads `profile` or `refused`, and closes the stream/connection. A `probe` never shares a stream with `hello`.
2. **Minimal baseline session (no `multi_transfer`):** Initiator opens bidi stream 0, completes `hello` → `hello`, and runs **at most one** accepted transfer (`offer` or `fetch`) or `delivery_check` sequence on stream 0, then closes the connection after `complete`.
3. **Persistent session (`multi_transfer` negotiated):**
   - Bidi stream 0 completes `hello` → `hello` and stays open as the session-alive channel (closing stream 0 ends the session cleanly).
   - Either peer may open new bidi control streams (bounded by negotiated `max_concurrent_transfers`) for sequential or concurrent `offer`, `fetch`, or `delivery_check` operations.
   - **Connection-level data stream dispatcher:** Receivers MUST run ONE connection-level dispatcher reading `PDD2` headers from `accept_uni()` and routing each stream by `(transfer_id, item_id)` (never letting two concurrent transfers race on `accept_uni()` or count raw stream totals across transfers). `transfer_id` MUST be unique across the lifetime of a session.
   - Resetting one transfer's control stream fails only that transfer; fatal framing/protocol errors on stream 0 close the connection.

### 2.2 Fail-Closed Operations & Privacy Before Confirmation

- **Mandatory fail-closed rule:** Unknown capabilities and optional fields are ignored, **except** that any operation carrying explicit authorization (`token`), destination, confidentiality, or route requirements MUST abort locally **before** sending `offer` or `fetch` if the peer does not support the required capability or policy. (Unlike v1, a client MUST NEVER silently strip `auth` and send an unauthenticated offer!)
- **Private pairing / rendezvous greeting:** During unauthenticated rendezvous or PAKE pairing (`#15`, `#16`), **BOTH** initiator and acceptor MUST omit `app`, `app_version`, `device_name`, and `device_kind` in `hello` until PAKE confirmation succeeds. Outside pairing, an acceptor omits display labels unless it would also answer `probe` for that peer.

### 2.3 Negotiated Limits (Exact Boundary Rules)

Every `hello` carries a `limits` object. Effective limit = `min(local, remote)` subject to hard floors and protocol ceilings:

| Field | Mandatory | Minimum | Hard Ceiling | Notes |
|---|---|---|---|---|
| `max_control_bytes` | Yes | 4,096 | 65,536 | Non-list control frames |
| `max_list_bytes` | Yes | 65,536 | 2,097,152 | `offer`, `accept`, `complete`, `delivery_status` |
| `max_items_per_page` | Yes | 1 | 10,000 | Per-page cap |
| `max_total_items` | Yes | 1 | 250,000 | Total items across all pages (baseline default: `max_items_per_page`) |
| `max_concurrent_streams` | Yes | 1 | 64 | Concurrent `PDD2` uni-streams per transfer |
| `max_concurrent_transfers` | If `multi_transfer` | 1 | 16 | Concurrent active transfer control streams per session |
| `max_path_bytes` | Yes | 255 | 1,024 | UTF-8 relative path cap |
| `max_file_bytes` | Optional | 1 | `2^53 - 1` | `null`/omitted = no policy cap disclosed (never expose raw free disk space) |
| `max_transfer_bytes` | Optional | 1 | `2^53 - 1` | `null`/omitted = no policy cap disclosed |

- Any limit below its minimum (including `0`) or above its hard ceiling is a malformed `hello` → close connection.
- `bao_chunk_log` is **fixed at `4`** (16 KiB chunk groups) in v2 — NOT negotiated via `min`.

### 2.4 Route Policy: Pre-Dial Enforcement & 4×4 Permission Matrix

- **Enforce local policy BEFORE dialing:** Local `route_policy` MUST be applied before iroh endpoint creation, public DNS/pkarr lookup, `h=` hostname resolution, and dialing. Remote `hello.route_policy` can only restrict further and cannot retroactively undo pre-handshake discovery.
- **Orthogonal permission model:** Each policy sets four permissions: `(public_lookup, signaling_relay, direct_paths, payload_relay)`:

| Policy | Public lookup (`dns.iroh.link`/DHT) | Signaling relay | Direct IP paths | File payload on relay |
|---|---|---|---|---|
| `auto` | Public + Private | Public + Private | Any | Public + Private |
| `direct_only` | Public + Private | Public + Private | Any | **None (0 bytes)** |
| `local_only` | **None** (mDNS / local `a=`) | **None** | Local LAN only | **None (0 bytes)** |
| `private_only` | Private only | Private only | Any | Private only |

- **Session intersection:** Intersect each column independently. Key combinations:
  - `direct_only ∩ private_only` = private lookup + private signaling + any direct path + **zero** payload on any relay.
  - `local_only ∩ private_only` = **empty** unless private infrastructure is on local LAN and no relay is used → otherwise **refuse** (fail closed).
  - `local_only` forbids **all** relays (both public and private).
- **Transport-level enforcement for `direct_only`:** File payload streams MUST be prevented at the transport layer from queuing or retransmitting bytes over a relay. If a transport binding cannot enforce zero relayed payload bytes (including retransmissions), it MUST reject `direct_only` as unsupported rather than relying on a post-hoc path-change callback.

### 2.5 Exact Fingerprint & PAKE Verification Codes

- **Static peer fingerprint** (for QR / in-person `EndpointId` check; NOT a session proof):
  - `h = BLAKE3("peerdrop/fingerprint/v2\0" || raw_32_byte_endpoint_id)`
  - Extract 3 unbiased 4-digit groups (`0000`–`9999`) via big-endian `u32` chunks with rejection sampling (`< 4_294_960_000`, falling back to XOF bytes if rejected), formatted `0000-0000-0000` (zero-padded). `#46` ships fixed hex → digit test vectors.
- **PAKE session SAS** (for interactive `x-pake-pair` / `x-short-code` confirmation):
  - Derived strictly from the RFC 9382 SPAKE2 confirmed key schedule (`Kc` / `Ke` bound to transcript + sorted `(peer_a, peer_b)` + `protocol = 2`), NEVER from intermediate `K`. Formatted as 6 zero-padded decimal digits (`000-000`) via the same unbiased extraction, with fixed test vectors in `#15`.

---

## 3. Control Messages, Pause/Cancel, Paged Trees & Receipts

Framing: `u32 BE length || UTF-8 JSON`. Reject frames exceeding the expected limit (`max_control_bytes` or `max_list_bytes`) on the 4-byte length prefix before allocation. All JSON integers live in `0..=2^53 - 1`.

### 3.1 `pause`, `cancel`, and Rate-Limited `progress`

- **`pause`** (either side, requires `pause`):
  ```json
  { "type": "pause", "transfer_id": "...", "item_ids": ["1"], "reason": "route_policy" }
  ```
  - Omitting `item_ids` pauses the whole transfer. Preserves verified partial files and checkpoints.
  - `reason`: `"user_paused"` | `"route_policy"` | `"backgrounded"` | `"network_changing"` | `"storage_pressure"`.
  - If a peer loses its only permitted path (cannot transmit `pause`), it halts data transmission locally and preserves partials cleanly.
- **`cancel`** (either side, baseline for whole transfer; `item_ids` requires `pause`):
  ```json
  { "type": "cancel", "transfer_id": "...", "item_ids": ["2"], "reason": "user_cancelled" }
  ```
  - Precedence: an item already entering atomic commit finishes as `"saved"`; `cancel` overrides `pause` and deletes cancelled partials.
  - **Bounded selections:** Every `item_ids` list MUST fit within `max_control_bytes` (64 KiB); bulk selections split across multiple sequential valid `pause`/`cancel` frames. Empty `item_ids: []` is malformed; duplicate IDs are ignored/deduplicated.
  - **Resuming:** Resuming paused items uses a fresh transfer attempt with a new `transfer_id` and the **same `delivery_id`** (no separate wire `resume` message).
- **`progress`** (advisory, rate-limited ≤ 4 Hz **per session/transfer**, NEVER per item):
  - Reports only changed active items (`item_id`, `phase`: `"waiting_consent"` | `"verifying_existing"` | `"transferring"` | `"committing"` | `"paused"`, `bytes_done`, `bytes_verified`).
  - Implementations enforce separate deadlines for consent, verification, stalled data, and total inactivity so unchanged progress cannot hold a connection open forever.

### 3.2 Paged Manifests & Explicit Paged Receipts (`paged_manifest`)

- **Canonical snapshot digest (`snapshot_blake3`):** Computed deterministically over item identities sorted by stable `item.id` (independent of JSON field order, directory walk order, or page boundaries) using domain `"peerdrop/snapshot/v2\0"`.
- **Upfront validation before consent/publication:**
  - Page 0 carries `manifest: { pages, total_items, total_bytes, snapshot_blake3 }`. Unknown-length items are disallowed inside exact-total paged manifests.
  - Receiver streams pages (`0..pages-1`), sending explicit `manifest_ack { transfer_id, page_index }` per page into a bounded temporary manifest on disk, verifying cumulative item count, cumulative bytes, cross-page path uniqueness/collision safety, and `snapshot_blake3` BEFORE final consent/publication.
- **Explicit paged `accept`, `complete`, and `delivery_status`:**
  - Never use `default_status: "saved"` (a lost page must never fabricate success!).
  - Each paged result message carries `{ delivery_id, snapshot_blake3, page_index, total_pages, items: [...] }` with complete, unique coverage of all offered items across `0..total_pages-1`.
  - `"unconfirmed"` is strictly a **sender-local** conclusion when evidence is missing — never sent by a receiver.
- **Privacy-safe conflict handling:** Detailed conflict dispositions (`renamed` / `replaced` / `skipped_exists`) remain **local by default** so write-only push tokens cannot probe existing filenames; the wire reports ordinary `saved`/`skipped` unless the recipient explicitly opts into disclosing disposition.

---

## 4. Data Stream Framing (`PDD2`) & Bao Range Recovery

### 4.1 Exact `PDD2` Binary Header Layout

```text
Offset  Size     Field          Encoding / Rule
------  -------  -------------  -----------------------------------------------
0       4 B      magic          ASCII "PDD2" (0x50 0x44 0x44 0x32)
4       1 B      mode           u8: 0 = single-pass, 1 = bao_ranges (others reject)
5       1 B      flags          u8: MUST be 0 in v2.0 core (unknown bits reject)
6       2 B      tid_len        u16 BE, 1..=64
8       tid_len  transfer_id    UTF-8 ASCII [A-Za-z0-9_-]
+0      2 B      iid_len        u16 BE, 1..=64
+2      iid_len  item_id        UTF-8 ASCII [A-Za-z0-9_-]
+0      8 B      offset         u64 BE byte offset (0 for unknown-length)
+8      8 B      body_len       u64 BE exact raw file bytes covered by this stream
                                (or u64::MAX for unknown-length in mode = 0 only)
```

- **`mode = 0` (Single-pass streaming):** Immediately followed by `body_len` raw file bytes + 32-byte whole-file BLAKE3 trailer + stream `FIN`. Works for unknown-length pipes (`body_len = u64::MAX`, `seekable: false`) with constant RAM.
- **`mode = 1` (BLAKE3/Bao verified range streaming, requires `bao_ranges`):**
  - Uses exact **`bao-tree` pre-order combined range encoding** with fixed `chunk_log = 4` (**16 KiB** chunk groups), committed to the item's 32-byte BLAKE3 root.
  - `offset` is chunk-group aligned (`offset % 16384 == 0`); `body_len` is the exact raw plaintext range length covered (aligned except EOF; `u64::MAX` forbidden in `mode = 1`).
  - Range requests in `accept` (or paged `range_request`) specify bounded sorted non-overlapping `[start_chunk_group, end_chunk_group)` ranges.
  - **Honest two-path recovery:**
    - When a seekable file's BLAKE3 root + outboard exist, `mode = 1` verifies and repairs arbitrary ranges with zero intact ranges resent over the network.
    - When a single-pass (`mode = 0`) transfer is interrupted before EOF (no root exists yet), retries resume via validated prefix check (or safe restart for non-seekable streams).
  - **Accurate Bao outboard budget:** At 16 KiB per group, `bao-tree` stores 64 bytes per block beyond the first (**~0.390625%**, i.e., **~195 MB** for a 50 GB file). Implementations MUST stream/page outboards (never hold whole large outboards in RAM), include outboard bytes in storage reservations, and subtract only **verified reusable extents** (never sparse file logical length!) from disk budgets.
  - **Concurrent range streams:** Receivers may open up to negotiated `max_concurrent_streams` ranges for one large file; `#34` benchmarks aggregate QUIC `send_window` vs. `stream_receive_window` before tuning defaults.

---

## 5. Authorization, Addressing, Filesystem & Diagnostics

- **Fresh per-operation token proofs (`token` + `multi_transfer`):** In persistent sessions, every protected `offer` or `fetch` binds its BLAKE3 keyed MAC to `(session_challenge, direction, operation, stream_id, transfer_id)` (with monotonic/unique `transfer_id` replay protection on the issuer), so multiple concurrent protected operations never collide on v1's single consumed challenge.
- **Crash-safe token quotas (`max_total_bytes`, `max_uses`):** Atomic reservation across concurrent transfers, durable spend before `accept`/data release, retry idempotency on the same `delivery_id`, and strict non-leaking `"token_invalid"` responses for unknown/revoked/wrong-peer tokens.
- **Strong revision identity & atomic receipt commit:** Never reuse saved receipts or partial ranges based solely on `mtime` or prefix for same-length edits. Persist a private commit intention before file publication and reconcile on startup; return `"unknown"` when reconciliation cannot prove arrival.
- **Universal links (`peerdrop://v2/...`) & private lookup:** Supports `a=<ip:port>`, `r=<relay>`, `h=<host:port>` (subject to pre-dial route policy), ≤250-byte QR hint prioritization + explicit non-QR fallback, verified App Link / explicit import guidance (`RFC 8252 §8.1`), and private relay + private pkarr/DNS lookup completely disabling n0 public servers.
- **Filesystem & OS safety:** Separate stable `item.id` from UTF-8 wire display paths (fixing duplicate root names and sender-side renaming collisions), enforce containment at actual open/publish syscalls (including `.peerdrop-partial`), fold Unicode NFC/NFD + case + Windows 260-char ceilings, apply OS Quarantine (`Zone.Identifier` / `com.apple.quarantine`) **before** publication on supported filesystems, and protect ALL secret-bearing artifacts (state DB, CLI transfer records, exported `.secret` files, temp files) with private permissions from creation on Unix and Windows.
- **Allowlist-only diagnostic traces (`#48`):** Diagnostic exports emit ONLY explicitly allowlisted structured fields with temporary peer/transfer aliases (never blacklist scrubbing).
- **Agent-first implementation surface (`#46`, `#10`, `#42`, `#48`):**
  - **Single machine-readable catalog (`#46`):** Ship a canonical JSON Schema beside `peerdrop-v2.md` covering every message, field, limit, capability, and error code so agents can validate generated messages directly.
  - **Actionable offline Verification Kit (`#10`):** One command runs conformance checks against any implementation and emits structured JSON failures (`test_id`, `expected`, `actual`, `spec_section`, `next_command`) so coding agents self-fix without human hand-holding.
  - **Dual Agent Skills + short routers (`#48`):** Ship `peerdrop` (using the CLI) and `implement-peerdrop` (<500 lines, step-by-step app integration with checkable "done when" tests), plus an `llms.txt` and short `AGENTS.md` (≤32 KiB) at the repo root.
  - **Agent build trial (`#42`):** Validate the entire builder surface by having a fresh agent build the clean-room third-party client using only `llms.txt`, `peerdrop-v2.md`, the skill, and the Verification Kit, measuring tool calls, tokens, and stalls.
