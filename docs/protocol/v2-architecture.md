# PeerDrop v2 — Wire & Extension Architecture Contract (Working Draft)

- **Status:** Working architecture contract (pre-freeze; governs all v2 implementation tickets)
- **Wire ALPN (iroh binding):** `/peerdrop/2`
- **URI Scheme:** `peerdrop://v2/<endpoint_id>`
- **Protocol Major:** `2`
- **v1 Compatibility Decision:** PeerDrop v2 is a clean-slate protocol design optimized for cross-app interoperability, reliability, security, and agent usability. **Waft will upgrade directly to v2** ([Waft #634](https://github.com/Today20092/waft/issues/634)); v2 does **not** carry v1 wire workarounds. The frozen [v1 specification](peerdrop-v1.md) and its fixtures remain archived in this repository for reference and optional dual-ALPN builds.

---

## 1. Core Architectural Choices

1. **Common Transport Binding:** All certified cross-app profiles implement the **iroh v2 binding** (`/peerdrop/2`) over QUIC with Ed25519 `EndpointId` (64 lowercase hex characters) as `peer_id`. Layer 1 wire rules remain independent of language, UI, and storage engine.
2. **One Session, Multiple Transfers:** A single authenticated QUIC connection runs one session-level `hello` on the first bidirectional stream (stream 0) and MAY open additional bidirectional control streams for sequential or bidirectional transfers (`offer`, `fetch`, `delivery_check`, `preview_request`) without tearing down NAT hole-punched paths.
3. **Baseline vs. Capability Registry:** Every v2 peer implements the minimal baseline (exchange one verified file, accept/decline/cancel, whole-file BLAKE3 check, per-item outcomes). Richer features are negotiated strictly through `hello.capabilities` and `hello.limits`; unknown fields and capabilities are ignored, and peers fail closed if a required policy or capability is absent.
4. **Unified BLAKE3 Integrity:** One 32-byte BLAKE3 root digest serves both single-pass streaming trailers (`mode = 0`) and Bao verified range proofs (`mode = 1`). No second hash algorithm exists anywhere in the protocol.

---

## 2. Session Handshake (`hello`)

Every v2 connection starts with `hello` → `hello` on the primary bidirectional control stream before any transfer, fetch, or check (unprompted LAN `probe` remains a standalone single-message stream).

### 2.1 Fields

```json
{
  "type": "hello",
  "protocol": 2,
  "app": "peerdrop-cli",
  "app_version": "0.2.0",
  "device_name": "build-box",
  "device_kind": "cli",
  "capabilities": [
    "multi_transfer",
    "pause",
    "bao_ranges",
    "parallel_ranges",
    "paged_manifest",
    "token",
    "fetch",
    "delivery",
    "text",
    "preview",
    "exec_mode",
    "symlink",
    "small_batch",
    "compress_zstd",
    "pake_pair",
    "short_code"
  ],
  "limits": {
    "max_control_bytes": 65536,
    "max_list_bytes": 2097152,
    "max_items_per_page": 10000,
    "max_total_items": 250000,
    "max_file_bytes": null,
    "max_transfer_bytes": null,
    "max_concurrent_streams": 8,
    "max_text_bytes": 65536,
    "max_path_bytes": 1024,
    "max_preview_bytes": 32768,
    "bao_chunk_log": 4
  },
  "route_policy": "auto",
  "challenge": "5f1c...64-hex-chars..."
}
```

### 2.2 Negotiation Rules

- **Identity separation:** `peer_id` comes strictly from the transport's authenticated Ed25519 key. `app`, `app_version`, `device_name`, and `device_kind` are untrusted display labels (sanitized, control/bidi/zero-width stripped, max 64 graphemes). An acceptor MUST omit display labels in `hello` unless it would also answer `probe` for that peer.
- **Limits intersection:** For every numeric limit present on both sides, the session applies `min(local, remote)`. Omitting a policy cap (`null`) means "no policy cap disclosed" — peers MUST NOT disclose raw free disk space without explicit consent.
- **Route policy intersection:** Ordered by strictness: `auto < direct_only < local_only`, with `private_only` restricting infrastructure to configured private relays/lookup. Effective session policy is the **strictest intersection** of both peers:
  - `auto`: prefers direct, allows encrypted relay fallback (and reports active path).
  - `direct_only`: permits relay/lookup for connection setup and control signaling, but **zero file data bytes** on a relay.
  - `local_only`: forbids external lookup (`dns.iroh.link`, public DHT), public relays, and non-local endpoints.
  - `private_only`: permits only explicitly configured private relay/lookup infrastructure; public fallback disabled.
  - Incompatible policies (e.g., one side requires `local_only` while only a relayed path exists) MUST pause or decline with `"route_policy"` before transmitting file bytes.
- **Standardized Visual Fingerprint & SAS:**
  - **Peer fingerprint (static, for QR/in-person key verification):** `BLAKE3("peerdrop/fingerprint/v2\0" || raw_32_byte_endpoint_id)`, formatted as 3 groups of 4 decimal digits (`0000-0000-0000` derived via unbiased modulo from the first 8 bytes) plus optional hex prefix.
  - **Session / PAKE SAS (for interactive pairing & short-code confirmation):** `BLAKE3("peerdrop/sas/v2\0" || K || min(peer_a, peer_b) || max(peer_a, peer_b))` formatted as 6 decimal digits (`000-000`). Both apps MUST compute the exact same digits.

---

## 3. Canonical Capability Registry

| Capability | Governs |
|---|---|
| `multi_transfer` | Multiple sequential or bidirectional control streams on one authenticated QUIC connection |
| `pause` | Wire-level `pause` / `resume` (preserving partials) and per-item `pause_item` / `cancel_item` |
| `bao_ranges` | `PDD2` verified range streaming (`mode = 1`, `chunk_log = 4` = 16 KiB chunk groups) and sparse repair |
| `parallel_ranges` | Multiple concurrent unidirectional range streams for one large file |
| `paged_manifest` | Multi-page `offer` / `accept` / `complete` / `delivery_status` above `max_items_per_page` |
| `token` | Capability tokens (`pdt_...`), peer-binding, byte/kind quotas, and challenge-response MAC proofs |
| `fetch` | Receiver-initiated pull transfers (`fetch` → `offer`) |
| `delivery` | Read-only `delivery_check` / `delivery_status` receipt recovery |
| `text` | Inline UTF-8 `text` items (≤ `max_text_bytes`) |
| `preview` | Out-of-band opt-in raster thumbnail requests (`preview_request` → `preview_data`) |
| `exec_mode` | Explicit opt-in preservation of POSIX executable bit |
| `symlink` | Explicit opt-in preservation of relative non-escaping symlinks |
| `small_batch` | Bounded multi-item small-file batching on one data stream with batched durability commits |
| `compress_zstd` | Bounded per-item zstd compression (never across separate items) |
| `dedup_scoped` | Exact duplicate content reuse strictly within the same authorized target/peer scope |
| `delta_scoped` | Changed-range transfer against an authorized prior base |
| `pake_pair` | Mutual SPAKE2/CPace pairing (`pair_start` → `pair_hello` → `pair_reveal` → `pair_confirm` → `pair_done`) |
| `short_code` | Serverless expiring one-use short-code rendezvous |

---

## 4. Control Stream Messages & Lifecycle

Framing stays `u32 BE length || UTF-8 JSON`, with `MAX_CONTROL_MESSAGE = 64 KiB` and `MAX_LIST_MESSAGE = 2 MiB` (only when expecting a list frame; reject on length prefix before allocation). All JSON integers stay in `0..=2^53 - 1`.

### 4.1 Transfer Control Additions (over v1)

- **`pause`** (either side, preserves partial files on disk):
  ```json
  { "type": "pause", "transfer_id": "...", "item_ids": ["1"], "reason": "route_policy" }
  ```
  - Omitting `item_ids` pauses the entire transfer.
  - Standard `reason` values: `"user_paused"`, `"route_policy"`, `"backgrounded"`, `"network_changing"`, `"storage_pressure"`.
  - Unlike `cancel`, `pause` MUST preserve verified partial files and checkpoints on the receiver.
- **`cancel`** (either side, permanent stop for selected scope):
  ```json
  { "type": "cancel", "transfer_id": "...", "item_ids": ["2"], "reason": "user_cancelled" }
  ```
  - Omitting `item_ids` cancels the entire transfer (same item-save boundary as v1: already-saved items stay saved; cancelled partial files are deleted).
- **Structured `progress`** (either side, advisory, rate-limited ≤ 4 Hz):
  ```json
  {
    "type": "progress",
    "transfer_id": "...",
    "item_id": "1",
    "phase": "verifying_existing",
    "bytes_done": 104857600,
    "bytes_verified": 104857600
  }
  ```
  - `phase`: `"waiting_consent"` | `"verifying_existing"` | `"transferring"` | `"committing"` | `"paused"`.
  - Prevents silent hangs/timeouts during long prefix or Bao verification on slow disks and phones.
- **Privacy-safe conflict `disposition` in `ItemResult`:**
  - Receivers MUST still never send local paths, saved filenames, or raw OS error strings.
  - `ItemResult` adds optional `"disposition"`: `"created"` | `"renamed"` | `"replaced"` | `"skipped_exists"` (alongside `status`: `"saved"` | `"received"` | `"paused"` | `"skipped"` | `"cancelled"` | `"failed"`).

### 4.2 Paged Manifests & Paged Receipts (`paged_manifest`)

When a tree exceeds `max_items_per_page` (or `max_list_bytes`):

1. **Upfront manifest header (on page 0 `offer`):**
   - `manifest`: `{ "pages": 6, "total_items": 54210, "total_bytes": 19756849561, "snapshot_blake3": "..." }`
   - Receiver prompts the user **once** and reserves disk budget **once** against `total_bytes`.
2. **Page progression:**
   - Each page carries `page_index` (`0..pages-1`) and stable item IDs.
   - `accept`, `complete`, and `delivery_status` MAY each carry `page_index` (or compact range summaries `{ "page_index": 0, "default_status": "saved", "exceptions": [...] }`) so **no control frame ever exceeds `max_list_bytes` (2 MiB)**, even for 250,000 items.
   - Interruption between pages resumes at the next unacknowledged `page_index` using the same `delivery_id` and `snapshot_blake3`.

---

## 5. Data Stream Framing (`PDD2`)

Unidirectional QUIC streams carry file bytes. Every `PDD2` stream starts with:

```text
+----------------+----------+----------+-------------------+------------------+
| magic: "PDD2"  | mode: u8 | flags:u8 | tid_len + tid ... | iid_len + iid .. |
+----------------+----------+----------+-------------------+------------------+
| offset: u64 BE | body_len: u64 BE    | mode-specific payload + verification |
+--------------------------------------+--------------------------------------+
```

- **`mode = 0` (Single-pass streaming):** Identical payload layout to v1 (`raw file bytes || 32-byte whole-file BLAKE3 trailer`). Supports unknown length (`body_len = u64::MAX`, `seekable = false` in offer) and constant-memory pipes/browser `File.stream()`.
- **`mode = 1` (BLAKE3/Bao verified range streaming, requires `bao_ranges`):**
  - Default chunk-group log: `bao_chunk_log = 4` (16 KiB = 16 × 1024 B BLAKE3 chunks, aligned with `iroh-blobs` / `bao-tree`).
  - `offset` and `body_len` specify the requested byte range (chunk-group aligned except EOF).
  - Payload carries interleaved Bao parent-node proofs + verified chunk groups committed to the item's 32-byte BLAKE3 root.
  - **Hybrid single-pass + Bao:** Seekable senders commit `blake3` root upfront (or compute + cache the tiny ~0.05% outboard tree on attempt 1 so retries repair arbitrary ranges without rereading gigabytes).
  - **Parallel ranges (`parallel_ranges`):** Receiver MAY request multiple non-overlapping ranges for one large file; sender opens up to `max_concurrent_streams` uni-streams for that file so a single huge file is not bottlenecked by the 2 MiB per-stream QUIC receive window.
- **`mode = 2` (Small-file batch, requires `small_batch`):** Bounded framing for multiple small files on one uni-stream, each with its own item ID, length, and 32-byte BLAKE3 digest, committed together with batched `fsync` before reporting `"saved"`.
- **`flags` bits:**
  - Bit 0 (`0x01`): Per-item zstd compressed payload (requires `compress_zstd`; bounded output/memory; never spans multiple items).
  - Bits 1–7: Reserved, MUST be `0`; receivers MUST reject unknown set bits.

---

## 6. Addressing, Locality, Links & Security Hardening

### 6.1 Universal Links (`peerdrop://v2/...`) & QR Budget

```text
peerdrop://v2/<endpoint_id>?m=<push|pull>&r=<relay_url>&a=<ip:port>&h=<host:port>#<token>
```

- `h` (optional, repeatable): DNS hostname + port hint (e.g., `nas.home.arpa:7777`) for stable local/private endpoints; ignored under `local_only` if it resolves outside approved local ranges.
- **QR size budget:** Generators producing QR payloads SHOULD stay ≤ **250 bytes** by prioritizing at most 1–2 best direct LAN/public hints + 1 relay URL (never dumping every local/VPN/IPv6 interface address).
- **HTTPS wrapper hygiene:** Web wrappers MUST pass `#<encoded>` in the fragment only and strip `window.location.hash` via `history.replaceState` immediately upon reading so secrets stay out of browser history, telemetry, `Referer`, and third-party scripts.

### 6.2 Private Infrastructure & Address Lookup

- Private/enterprise deployments MUST be able to configure **both** custom relays AND custom address lookup (self-hosted pkarr/DNS, Mainline DHT toggle, or static `a=`/`h=` hints) and completely disable public n0 relays and `dns.iroh.link`.

### 6.3 Accurate LAN vs. VPN Locality

- A path counts as **local LAN** only when it is direct (never relayed), matches a local link/subnet interface (or mDNS-verified local address), and is **not** a VPN/CGNAT tunnel interface (excluding `100.64.0.0/10`, Tailscale/WireGuard ULA `fd7a:115c:a1e0::/48`, and virtual tunnel adapters unless explicitly trusted by policy).

### 6.4 Security & Abuse Controls

- **Serverless PAKE global lockout (`short_code`):** Listeners MUST enforce a **global** (cross-`peer_id`) cap of 1–3 failed PAKE guesses per code before burning/rotating the slot, plus slot-collision mitigation and short TTL.
- **Sybil & prompt-flooding caps:** Enforce global caps on concurrent unauthenticated handshakes and pending user consent prompts (not solely per-`peer_id`).
- **Token quotas & peer binding:** Support pre-bound `peer_id`, race-free Trust-On-First-Use binding, optional `max_total_bytes` across uses, allowed item-kind/metadata restrictions, and explicit live-vs-snapshot `pull` share handling.
- **Secrets at rest:** Protect peer private keys and token records via OS keychain or strict per-user ACLs on **all** platforms (Unix `0700`/`0600` **and** Windows owner-only DACL).
- **OS Quarantine / Mark-of-the-Web:** Native receivers SHOULD tag files received from unknown/unpaired peers (`Zone.Identifier` on Windows, `com.apple.quarantine` on macOS).
- **Safe previews (`preview`):** Out-of-band `preview_request` → `preview_data`, capped at `max_preview_bytes` (default 32 KiB), strict raster magic-byte allowlist (JPEG, PNG, WebP only — never SVG or HTML).
- **Sender & Receiver Path Hygiene:** Senders transmit raw valid POSIX relative paths (no sender-side renaming collisions). Receivers reject file-vs-directory prefix collisions, enforce Unicode NFC/NFD collision folding, respect total OS path-length ceilings (including Windows 260-char paths), and never silently overwrite.

---

## 7. Diagnostics & Agent-First Usability

- **Redacted Diagnostic Trace:** Implementations SHOULD support exporting a structured JSONL protocol trace that automatically redacts `pdt_` tokens, PAKE passwords, file contents, and local filesystem paths so cross-app bugs can be shared safely.
- **CLI & Agent Contract:** The reference `peerdrop` CLI emits one structured JSON object per command with stable `reason` codes and `next` commands, refuses inline secrets on the command line (secret files only), exposes machine-readable `peerdrop describe`, ships a synced agent `SKILL.md`, and is regression-tested with automated agent trials (`scripts/peerdrop-agent-trials.py`).
