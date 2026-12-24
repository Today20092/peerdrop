# `x-content-reuse`: 1-RTT Outboard Hint for Verified Content Reuse

- **Status:** Draft Extension RFC (experimental, off by default, not part of PeerDrop v2.0).
- **Capability name:** `x-content-reuse` (requires `bao_ranges`).
- **Related documents:** [`peerdrop-v2.md`](../peerdrop-v2.md) (§7.4, §7.5, §9.6, §11.1), [`docs/extensions.md`](../../extensions.md), [`docs/benchmarks/content-reuse.md`](../../benchmarks/content-reuse.md).

MUST, MUST NOT, SHOULD and MAY have the meaning of RFC 2119.

---

## 1. Motivation

PeerDrop v2.0 already supports verified content reuse without any new wire messages (§9.6): when a peer sends an updated version of a file it previously delivered into the same folder, the receiver copies and verifies its prior file and uses standard `bao_ranges` (§7.4) to locate differing chunk groups.

However, without a hint on the wire, locating an edit inside a large file via `bao_ranges` requires up to **7 sequential probe RTTs** (1 initial last-group request + up to 6 binary/boundary probe rounds; [`content-reuse.md`](../../benchmarks/content-reuse.md)). On loopback that costs milliseconds, but on a 100–200 ms WAN or relay path, 7 sequential RTTs adds 0.7–1.4 seconds of idle stall before bulk transfer begins.

`x-content-reuse` lets the receiver request a bounded **Bao top-tree** (pre-order 64-byte parent chaining-value pairs down to a bounded depth, with zero file bytes) for an offered item right alongside `accept`. In **1 RTT**, the receiver authenticates every node in the top-tree against `offer.item.blake3`, compares its local verified base copy against every subtree in one local pass, and immediately sends the exact `range_request` for only the differing chunk groups — while strictly preserving every zero-oracle security invariant of §9.6.

---

## 2. Zero-Oracle Security Invariant

`x-content-reuse` MUST preserve EVERY security rule of §9.6 without exception:

1. **Base eligibility is unchanged.** A receiver MAY only consider reusing a local file when:
   - the file was previously delivered by this exact `peer_id` into this exact destination folder at this exact offered `path`, and saved under that path;
   - the private reuse note (keyed hash of `peer_id` + `path` in `.peerdrop-reuse`, readable by owner only) exists and its recorded length and modification time match the file on disk (if either differs, the receiver MUST NOT open or read the file);
   - the receiver copies the file into `.peerdrop-partial` and verifies its whole-file BLAKE3 digest against the note **before** sending `accept` or `x-reuse_tree_request`;
   - at most one active reuse copy per base file exists at a time.
2. **No third-party file oracle.** If no eligible §9.6 base exists for `(peer_id, folder, path)`, the receiver MUST NOT open any file on disk and MUST NOT send `x-reuse_tree_request`. Therefore another peer's offer causes zero extra disk I/O and zero observable timing difference.
3. **No new information leaked to the sender.**
   - What the sender learns from `x-reuse_tree_request`: only that the receiver still holds an unchanged copy of a file **this sender previously sent there** — the exact same single bit the sender already learns under §9.6 when the receiver requests partial `ranges` on attempt 1 of a new `delivery_id`.
   - What the sender sends in return: strictly internal Bao parent chaining values of the **new file the sender is already offering** to this receiver (which the receiver is already authorized to fetch in full via `bao_ranges`). No unrelated file or secret is ever hashed or exposed.
4. **Zero trust in unverified hints.** Every 64-byte parent pair in a `mode = 4` top-tree stream MUST chain cryptographically to `offer.item.blake3` (verified top-down with the exact BLAKE3 `PARENT` / `ROOT` rules of §7.5) before any local bytes are compared or marked verified. A corrupted or forged hint can never trick a receiver into trusting wrong local bytes.

---

## 3. Capability Negotiation and Activation

- **Capability string:** `x-content-reuse` in `hello.capabilities`. Off by default (§4.4).
- **Dependency:** `x-content-reuse` operates ONLY when **both** `x-content-reuse` AND `bao_ranges` are negotiated. If `bao_ranges` is not negotiated, neither peer sends `x-reuse_tree_request`, `x-reuse_tree_refused`, or `mode = 4` streams.
- **Eligible items:** an accepted item with `kind == "file"`, known `size > 16_384` (at least 2 Bao chunk groups), offered `blake3`, and accepted with `ranges` (typically `ranges: [[G - 1, G]]` to prove `size` per §7.5 while requesting the top-tree in the same flight!).
- **Transparent fallback:** if the sender refuses a hint (`x-reuse_tree_refused`) or the hint stream fails, the receiver falls back seamlessly to standard §9.6 `bao_ranges` probing with zero transfer failure.

---

## 4. Wire Format

### 4.1 Control Messages

Both messages travel on the transfer's control stream, follow §3.1 and §3.2, are bounded by effective `max_control_bytes`, and are malformed if `x-content-reuse` and `bao_ranges` are not both negotiated or if sent outside the **Accepted** state (§6.2).

#### `x-reuse_tree_request` (file receiver -> file sender)

The receiver MAY pipeline `x-reuse_tree_request` immediately after `accept` (same flight = **1 RTT** total before exact diff ranges are requested):

```json
{
  "type": "x-reuse_tree_request",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "item_id": "1",
  "range": [0, 16384],
  "depth": 10,
  "max_bytes": 65536
}
```

| Field | Required | Rule |
| --- | --- | --- |
| `transfer_id` | Yes | Current transfer's `transfer_id` |
| `item_id` | Yes | Id of an item accepted with `ranges` that has not yet settled |
| `range` | Yes | `[start, end)` in 16 KiB chunk groups (`0 <= start < end <= G`) matching an exact subtree node of the Bao tree (for the initial request, `[0, G]`) |
| `depth` | Yes | Integer in `[1, 16]`: maximum levels of parent-node pairs to emit below the root of `range` |
| `max_bytes` | Yes | Integer in `[64, 262144]` (64 B to 256 KiB): receiver's hard byte cap for the response stream |

**Subtree-node alignment rule for `range`:**
`range = [start, end)` MUST match an actual internal node of the file's Bao binary tree (§7.5's `left_len` split starting from `(0, size)`). For the first request this is always `[0, G]`, which is the root of the entire file. A `range` that does not correspond to a node in the Bao tree, or has `start >= end` or `end > G`, is malformed (close/reset with code `1`).

**Request budget:**
- At most **4** `x-reuse_tree_request` messages per item (1 covers files up to ~1 GiB at 256 KiB granularity; 2 cover files up to 50+ GiB at 16 KiB granularity).
- Aggregate `max_bytes` requested across all hints for one item MUST NOT exceed **1,048,576 bytes** (1 MiB).
- Exceeding either bound is malformed (code `1`).

#### `x-reuse_tree_refused` (file sender -> file receiver)

If the sender cannot or chooses not to serve a top-tree hint (for example, it is busy or has not built the outboard yet):

```json
{
  "type": "x-reuse_tree_refused",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "item_id": "1",
  "range": [0, 16384],
  "reason": "busy"
}
```

`reason` is `"busy"`, `"too_large"`, `"unsupported"`, or `"internal"` (unknown codes read as `"internal"`). Upon receiving `x-reuse_tree_refused`, the receiver MUST fall back to standard §9.6 `bao_ranges` probing.

### 4.2 Binary Top-Tree Stream (`PDD2`, Mode 4)

The sender answers a valid `x-reuse_tree_request` with one QUIC unidirectional data stream using `PDD2` `mode = 4`:

```text
Offset      Size          Field        Rule
0           4             magic        ASCII PDD2 (50 44 44 32)
4           1             mode         4 (Bao top-tree hint, only with x-content-reuse + bao_ranges)
5           1             flags        0 (any other value is a protocol error)
6           2             tid_len      1 to 64
8           tid_len = T   transfer_id  As in §3.2
8 + T       2             iid_len      1 to 64
10 + T      iid_len = I   item_id      Offered file's item id (§3.2)
10 + T + I  8             offset       start * 16,384 (multiple of 16,384; < size)
18 + T + I  8             body_len     Exact payload bytes: multiple of 64, 64 <= body_len <= max_bytes
```

**Header validation (connection protocol error, close code `1`):**
- `mode = 4` when `x-content-reuse` or `bao_ranges` is NOT negotiated;
- `mode = 4` with `flags != 0`;
- `mode = 4` with `offset % 16_384 != 0`;
- `mode = 4` with `body_len == UNKNOWN` (`2^64 - 1`), `body_len == 0`, `body_len % 64 != 0`, or `body_len > 262_144`.

**Payload layout (pure parent pairs, zero file bytes):**

```text
header (mode = 4, flags = 0) | pre-order 64-byte Bao parent pairs for `range` up to `depth` | end of stream (FIN)
```

Exact emission algorithm (same left-heavy tree geometry as §7.5, emitting **parent pairs only** down to `depth`, and stopping cleanly when `max_bytes` would be exceeded):

```text
emit_tree(node_offset, node_len, remaining_depth):
  if node_len <= 16384 or remaining_depth == 0:
      return
  left = largest 16384 * 2^k strictly smaller than node_len
  write CV(node_offset, left) || CV(node_offset + left, node_len - left)    # 64 bytes
  emit_tree(node_offset, left, remaining_depth - 1)
  emit_tree(node_offset + left, node_len - left, remaining_depth - 1)
```

Before sending, the sender computes the exact count of parent nodes emitted for `(range, depth)`. If `node_count * 64 > request.max_bytes`, the sender MUST reduce `effective_depth` to the largest `d` (`1 <= d <= request.depth`) whose `node_count(range, d) * 64 <= request.max_bytes` (or send `x-reuse_tree_refused` with `"too_large"` if even `d = 1` exceeds `max_bytes`), and sets `body_len = node_count(range, effective_depth) * 64`.

---

## 5. Receiver Verification and 1-RTT Diff Algorithm

When the `mode = 4` stream arrives for an active request `(range = [start, end), depth, max_bytes)`:

1. **Determine `effective_depth`:** from `body_len` and `(start, end, size)`, compute the unique `d` (`1 <= d <= depth`) such that `node_count(range, d) * 64 == body_len`. If no such `d` exists or `body_len > max_bytes`, stop the stream with code `0` and fall back to §9.6.
2. **Authenticate top-down against trusted CV:**
   Let `expected_root` be `offer.item.blake3` (with `is_root = true`) when `range == [0, G]`, or the previously verified subtree CV (with `is_root = false`) for a narrowed follow-up request.

   ```text
   verify_and_diff(node_offset, node_len, expected_cv, is_root, remaining_depth):
     if node_len <= 16384 or remaining_depth == 0:
         # Frontier subtree: check our verified §9.6 local base copy!
         if node_offset + node_len <= base_len:
             local_cv = blake3_subtree_cv(base_file[node_offset : node_offset + node_len],
                                          first_chunk = node_offset // 1024,
                                          is_root = is_root)
             if local_cv == expected_cv:
                 mark_verified_groups(node_offset // 16384, ceil((node_offset + node_len) / 16384))
                 return
         record_mismatch_subtree(node_offset, node_len, expected_cv)
         return

     pair = read_exact(64)
     if blake3_parent(pair, is_root) != expected_cv:
         raise HintInvalid   # stop stream with code 0; fall back to §9.6
     save_verified_outboard_pair(node_offset, node_len, pair)
     left = largest 16384 * 2^k strictly smaller than node_len
     verify_and_diff(node_offset, left, pair[0:32], false, remaining_depth - 1)
     verify_and_diff(node_offset + left, node_len - left, pair[32:64], false, remaining_depth - 1)
   ```

3. **Verify FIN:** after `verify_and_diff` finishes, the stream MUST end immediately (EOF). Any trailing byte discards the unverified remainder and stops the stream with code `0`.
4. **Check `size` proof:** remember §7.5 — `size` is only proved once the **last** chunk group `G - 1` has been verified against `blake3` (which happens in parallel via `accept`'s `ranges: [[G - 1, G]]`!). The receiver MUST NOT mark the file whole until group `G - 1` and all groups `0..G - 1` are verified.
5. **Emit exact `range_request`:**
   - Coalesce adjacent mismatched frontier subtrees into sorted, non-overlapping `[start, end)` ranges.
   - If the file is completely unrelated (all frontier subtrees differ and 0 match), immediately request the whole file in ranges (matching §9.6's 1-look fast-fail for rewritten files, with zero wasted probe rounds!).
   - If only a few large frontier subtrees differ (e.g., on a 50 GiB file where depth 12 leaves 12 MiB frontier subtrees), the receiver MAY issue 1 follow-up `x-reuse_tree_request` on each differing subtree (within the 4-request / 1 MiB budget) to narrow to 16 KiB granularity before issuing `range_request`.
   - Otherwise, send `range_request` for the exact differing groups in **1 RTT**!

### Example Bandwidth & RTT Savings

| File size | Groups `G` (16 KiB) | Top-tree depth | Hint size (1 RTT) | Frontier granularity | §9.6 probes vs `x-content-reuse` |
| --- | ---: | ---: | ---: | ---: | --- |
| 64 MiB | 4,096 | 8 | 16 KiB | 256 KiB | 6–7 RTTs -> **1 RTT** |
| 256 MiB | 16,384 | 10 | 64 KiB | 256 KiB | 6–7 RTTs -> **1 RTT** |
| 1 GiB | 65,536 | 12 | 256 KiB | 256 KiB | 6–7 RTTs -> **1 RTT** |
| 50 GiB | 3,276,800 | 12 + 10 | 256 KiB + 64 KiB | 16 KiB | 7+ RTTs -> **2 RTTs** |

---

## 6. Security Considerations and Threats

| Threat | Mitigation |
| --- | --- |
| Receiver probes whether sender has files or forces CPU exhaustion | Hints are only served for accepted items of the sender's own active `offer` (which already computed `blake3` and Bao outboard); bounded to 4 requests and 1 MiB total per item; sender may refuse with `busy`. |
| Sender sends forged parent hashes to cause receiver to skip or trust wrong local bytes | Every parent pair is verified top-down against `offer.item.blake3` before any local bytes are checked; a mismatch discards the hint immediately. |
| Sender uses hint request as a local file oracle against third-party or user-edited files | Strict §9.6 base eligibility rules: receiver only checks the keyed note for `(peer_id, folder, path)`, skips modified files without reading them, and never sends `x-reuse_tree_request` without a verified base from this same sender. |
| Memory exhaustion on receiver from oversized hint | Hard `max_bytes` cap `<= 256 KiB` per stream and streaming pre-order verification using O(depth) = O(16) stack space. |
| Unnegotiated `mode = 4` or `x-reuse_tree_request` | Connection protocol error (code `1`). |

---

## 7. Bad-Input Vectors Required Before Promotion

Per [`docs/extensions.md`](../../extensions.md), before promotion `x-content-reuse` requires:

1. **WAN / relay measurements** (#34, [`content-reuse.md`](../../benchmarks/content-reuse.md)) on 100–200 ms RTT links for 256 MiB, 1 GiB, and 50 GiB updated files comparing §9.6 probing against `x-content-reuse`.
2. **Two independent implementations** (Rust and Python) exchanging hints and reusing edited files in both directions.
3. **Schema (`x-content-reuse.schema.json`) and bad-input vectors (`content-reuse-v2.json`)** covering:
   - `x-reuse_tree_request` or `mode = 4` without both `x-content-reuse` and `bao_ranges` negotiated -> protocol error (code `1`);
   - `mode = 4` with `flags != 0`, unaligned `offset`, `body_len % 64 != 0`, `body_len == UNKNOWN`, or `body_len > 262_144` -> protocol error (code `1`);
   - `range` not aligned to a Bao tree node, `depth == 0` or `depth > 16`, or `max_bytes < 64` or `> 262_144` -> malformed (code `1`);
   - 5th `x-reuse_tree_request` on one item or cumulative `max_bytes > 1 MiB` -> malformed (code `1`);
   - flipped bit in a parent pair -> hint rejected, zero local groups falsely trusted, clean fallback to §9.6;
   - trailing byte after pre-order parent pairs -> stream stopped (`0`), fallback to §9.6;
   - third-party peer or user-edited file -> receiver sends zero `x-reuse_tree_request` messages and downloads the whole file.
