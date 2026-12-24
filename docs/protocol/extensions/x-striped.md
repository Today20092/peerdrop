# `x-striped`: Multi-Stream Striped Transfers for Unhashed Large Files

- **Status:** Draft Extension RFC (experimental, off by default, not part of PeerDrop v2.0).
- **Capability name:** `x-striped`.
- **Related documents:** [`peerdrop-v2.md`](../peerdrop-v2.md) (§2.2, §4.3, §4.4, §7.1–§7.6), [`docs/extensions.md`](../../extensions.md).

MUST, MUST NOT, SHOULD and MAY have the meaning of RFC 2119.

---

## 1. Motivation

In PeerDrop v2.0, sending a single large file (for example, a 20 GiB video or disk image) has two options:

1. **Mode 0 (§7.2):** starts streaming immediately with zero pre-hashing, but uses a **single** QUIC unidirectional stream. On QUIC stacks that cap each stream's receive window at 2 MiB to stay below the 1,024-gap disconnect limit (§2.2, such as `noq`), a single stream over a 50 ms RTT WAN link is capped at `2 MiB / 0.05 s = 40 MiB/s` (320 Mbps) even on a 1 Gbps or 10 Gbps link.
2. **Mode 1 (`bao_ranges`, §7.4–§7.5):** already opens up to `max_concurrent_streams` parallel streams, but requires the sender to read and hash the **entire file upfront** to include `blake3` in `offer` and build the Bao outboard before the first file byte crosses the wire.

`x-striped` enables a sender to stripe a single large seekable file of known `size` across up to `effective max_concurrent_streams` parallel data streams (`mode = 3`) with **zero pre-hashing** before transfer begins, while preserving:
- immediate per-stripe BLAKE3 authentication (so a corrupted or lost stripe is retried individually without discarding the rest of the file);
- **zero-second-pass** whole-file BLAKE3 verification on both sender and receiver by aligning stripes to BLAKE3 subtree boundaries; and
- clean fallback to standard Mode 0 (§7.2) when the peer does not negotiate `x-striped`.

---

## 2. Capability Negotiation and Eligibility

- **Capability string:** `x-striped` in `hello.capabilities`. Off by default (§4.4).
- Negotiated only when BOTH peers list `x-striped`. A peer without `x-striped` behaves identically to v2.0.
- **Item eligibility:** a sender MAY use `mode = 3` stripe streams for an accepted item ONLY when all of these hold:
  1. `item.kind == "file"`.
  2. `item.size` is known and `item.size >= 1`.
  3. `item.seekable` is not `false`.
  4. The item was accepted without `ranges` (either whole file `offset = 0`, or prefix resume `0 < offset < size` with verified `prefix_blake3` per §7.2) and is not a proof-only request (`offset == size`, §9.4).
- **Recommended sender threshold:** senders SHOULD only stripe files of at least **4 MiB** (`4,194,304` bytes) and use plain Mode 0 (or `x-small-batch`) for smaller files. Receivers MUST accept any eligible file of `size >= 1` sent in `mode = 3`.
- A sender MAY mix Mode 0, Mode 1, Mode 2 (`x-small-batch`), and Mode 3 (`x-striped`) streams for different items within the same transfer, subject to effective `max_concurrent_streams`. A single item MUST NOT mix Mode 0 and Mode 3 streams within one transfer attempt.

---

## 3. Stripe Partitioning and BLAKE3 Alignment

### 3.1 Alignment Unit

Define `STRIPE_UNIT = 1_048_576` bytes (1 MiB = 1,024 BLAKE3 1 KiB chunks = one complete depth-10 BLAKE3 subtree).

Let `start_offset` be `0` (for a whole file) or the verified prefix resume offset `accepted_offset` (`0 < accepted_offset < size`, when the sender's prefix check per §7.2 succeeded; if the prefix check failed, `start_offset = 0`).

The sender partitions `[start_offset, size)` into `S` non-overlapping, contiguous stripes (`1 <= S <= 65_536`):
- Stripe 0 starts at `start_offset`. If `start_offset` is not a multiple of `STRIPE_UNIT`, Stripe 0 SHOULD end at `min(size, ceil(start_offset / STRIPE_UNIT) * STRIPE_UNIT)` so every subsequent stripe starts on a `STRIPE_UNIT` boundary.
- Every stripe `i > 0` MUST start at a multiple of `STRIPE_UNIT` (`offset % 1_048_576 == 0`).
- Every stripe except the last MUST have `body_len` that is a positive multiple of `STRIPE_UNIT` (for example 1 MiB, 2 MiB, or 4 MiB; recommended stripe size: `max(1 MiB, min(16 MiB, ceil((size - start_offset) / (4 * max_concurrent_streams))))` rounded up to a multiple of `STRIPE_UNIT`).
- The last stripe ends at exactly `size` (`offset + body_len == size`).

### 3.2 Zero-Second-Pass Whole-File BLAKE3 Computation

Because every BLAKE3 chunk is 1,024 bytes and `STRIPE_UNIT = 1,024 * 1,024` bytes is a power-of-two multiple of chunks, every aligned 1 MiB block `[k * STRIPE_UNIT, min((k + 1) * STRIPE_UNIT, size))` is an independent BLAKE3 subtree with starting chunk counter `k * 1024`.

- **When `start_offset % STRIPE_UNIT == 0`** (including all fresh transfers with `start_offset == 0`):
  Both sender and receiver compute the 32-byte BLAKE3 chaining value (CV) of each 1 MiB block inside each stripe **in parallel as stripes are read/written**, using standard BLAKE3 tree hashing with `chunk_counter = block_offset / 1024` (and `ROOT` flag only when the entire file has `<= 1` chunk). Once all stripes complete, folding the `ceil(size / 1 MiB)` block CVs using BLAKE3's standard left-heavy binary parent merge (identical to §7.5's `left_len` split!) yields the **exact standard whole-file BLAKE3 digest** in microseconds, with **zero second disk read**!
- **When `start_offset % STRIPE_UNIT != 0`** (unaligned Mode 0 prefix resume):
  The receiver already holds the prefix bytes `[0, start_offset)` on disk (hashed during prefix check before `accept`). Before committing the file, the receiver verifies the whole-file BLAKE3 sequentially across `[0, size)` (or computes the partial first 1 MiB block CV from `[floor_1mib, ceil_1mib)` and folds all 1 MiB block CVs).

---

## 4. Wire Format

### 4.1 Data Stream Header (`PDD2`, Mode 3)

Each stripe travels on its own QUIC unidirectional data stream using the `PDD2` header of §7.1:

```text
Offset      Size          Field        Rule
0           4             magic        ASCII PDD2 (50 44 44 32)
4           1             mode         3 (striped file transfer, only with x-striped)
5           1             flags        0 (any other value is a protocol error)
6           2             tid_len      1 to 64
8           tid_len = T   transfer_id  As in §3.2
8 + T       2             iid_len      1 to 64
10 + T      iid_len = I   item_id      Offered file's item id (§3.2)
10 + T + I  8             offset       Byte offset where this stripe starts (< size)
18 + T + I  8             body_len     Exact byte length of this stripe (>= 1; UNKNOWN forbidden)
```

**Header validation (connection protocol error, close code `1`):**
- `mode = 3` when `x-striped` is NOT negotiated;
- `mode = 3` with `flags != 0`;
- `mode = 3` with `body_len == 0` or `body_len == 2^64 - 1` (`UNKNOWN`);
- `offset + body_len > 2^53 - 1`.

### 4.2 Stripe Stream Payload

```text
header (mode = 3, flags = 0) | body_len file bytes | stripe_blake3 (32 bytes) | end of stream (FIN)
```

Where `stripe_blake3` is domain-separated and bound to the stripe's exact position and length:

```text
stripe_blake3 = BLAKE3(
  "peerdrop/stripe/v1\0" || u64_be(offset) || u64_be(body_len) || file_bytes
)
```

- **No bytes after the trailer:** after the 32-byte `stripe_blake3`, the stream MUST end immediately with FIN. Any trailing byte fails the stripe (`not_received`).
- **Sender source change:** if the sender detects that the file's size or modification time changed while reading a stripe, it ends the stripe stream early with FIN (not reset, §7.6) and does NOT send `x-stripe_done`.

### 4.3 Control Messages

Both messages travel on the transfer's control stream, follow §3.1 and §3.2, are bounded by effective `max_control_bytes`, and are malformed if `x-striped` is not negotiated or if sent outside the **Accepted** state (§6.2).

#### `x-stripe_done` (file sender -> file receiver)

Sent once the sender has dispatched all stripes covering `[start_offset, size)` and computed the whole-file BLAKE3 digest:

```json
{
  "type": "x-stripe_done",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "item_id": "1",
  "start_offset": 0,
  "stripes": 16,
  "blake3": "ea8f163db38682925e4491c5e58d4bb3506ef8c14eb78a86e908c5624a67200f"
}
```

| Field | Required | Rule |
| --- | --- | --- |
| `transfer_id` | Yes | Current transfer's `transfer_id` |
| `item_id` | Yes | Id of an accepted eligible file being sent in Mode 3 |
| `start_offset` | Yes | `0` or the accepted `prefix_offset` (must match the stripes actually sent) |
| `stripes` | Yes | Total number of stripes in the partition (`1..=65536`) |
| `blake3` | Yes | 64 lowercase hex chars: standard whole-file BLAKE3 digest over `[0, size)` |

Sending `x-stripe_done` twice for the same item, or for an item not accepted as whole/prefix file, or with `start_offset` neither `0` nor the accepted offset, is malformed (close/reset with code `1`).

#### `x-stripe_retry` (file receiver -> file sender)

If one or more stripe streams truncate, are reset, fail `stripe_blake3`, or have trailing bytes, the receiver MAY ask the sender to resend those exact stripes without abandoning the rest of the file:

```json
{
  "type": "x-stripe_retry",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "item_id": "1",
  "stripes": [[1048576, 1048576], [8388608, 1048576]]
}
```

| Field | Required | Rule |
| --- | --- | --- |
| `transfer_id` | Yes | Current transfer's `transfer_id` |
| `item_id` | Yes | Id of the active Mode 3 item |
| `stripes` | Yes | 1 to 64 `[offset, body_len]` pairs, sorted by `offset`, non-overlapping, each `body_len >= 1` and `offset + body_len <= size` |

- **Retry cap:** a receiver SHOULD retry any given stripe at most **2 times** before failing the item (`"hash_mismatch"` if a digest check failed, else `"not_received"`).
- A sender MAY close the connection (or reset the transfer's control stream under `multi_transfer`) with code `1` if the receiver requests more than **256** total retried stripes for one item or requests out-of-bounds/overlapping intervals.
- A `x-stripe_retry` that crosses a `pause` or `cancel` of its item is ignored by the sender.

---

## 5. Receiver Verification, Commit, and Failure Handling

1. **Bounds check before writing:** when a `mode = 3` stream arrives for an accepted eligible item:
   - If the item already received a `mode = 0` stream, or was accepted with `ranges` or as a proof-only item, or `offset + body_len > item.size`, or `(offset != 0 and offset != accepted_offset and offset % STRIPE_UNIT != 0)`, or the interval `[offset, offset + body_len)` overlaps an already-verified or currently-active stripe: stop the stream with code `0` and drop its bytes without modifying the partial file.
   - If the item had an accepted `prefix_offset > 0` and a stripe arrives with `offset == 0`, the sender chose to start over from `0` (§7.2): discard the old prefix and track `[0, size)`.
2. **Per-stripe verification:** read `body_len` bytes into the partial file at `offset` (updating `stripe_blake3` and 1 MiB block CVs), read the 32-byte trailer, and verify EOF immediately after.
   - If `stripe_blake3` matches: mark `[offset, offset + body_len)` as verified in the item's interval map and update disk reservation accounting (§9.2).
   - If `stripe_blake3` mismatches, stream truncates, or bytes follow the trailer: do NOT mark the interval verified; request a retry via `x-stripe_retry` (up to 2 retries per stripe) or fail the item.
3. **Whole-file verification and commit:** once BOTH:
   - the verified interval map covers `[start_offset, item.size)` completely with zero gaps, AND
   - `x-stripe_done` has arrived with `start_offset` matching and `blake3`:
   Compute the whole-file BLAKE3 digest over `[0, item.size)`.
   - Verify it equals `x-stripe_done.blake3` AND (if `offer` included `blake3`) equals `item.blake3`.
   - On mismatch: delete the partial file and settle the item as `"failed"` with `"hash_mismatch"`.
   - On match: apply the download mark (§9.2), apply `x-exec` if allowed (§11.4), fsync, rename to final path, record durable result, and settle as `"saved"` (or `"received"`).
4. **Pause / disconnect recovery:**
   - Verified stripes remain in the partial file on disk.
   - If a contiguous verified prefix `[0, P)` exists (`P > 0`), the next transfer attempt can immediately resume from `offset = P` with `prefix_blake3` using **standard v2.0 Mode 0 (§7.2)** or `x-striped` — requiring zero extra metadata format on disk!

---

## 6. Security Considerations and Threats

| Threat | Mitigation |
| --- | --- |
| Sender swaps two stripes or replays a stripe at another offset | `stripe_blake3` binds `offset` and `body_len` with a domain separator (`"peerdrop/stripe/v1\0"`), AND whole-file BLAKE3 verifies the entire assembled file before commit. |
| Sender writes past offered `size` or creates a giant sparse file | Receiver checks `offset + body_len <= item.size` before writing a single byte, and reserves full `item.size` before `accept` (§9.2). |
| Sender sends overlapping stripes to corrupt verified bytes or race disk writes | Receiver tracks active + verified intervals and stops any overlapping stream with code `0` before writing. |
| Malicious receiver floods `x-stripe_retry` for amplification | Sender caps total retried stripes per item (256) and rejects invalid/overlapping retry requests with code `1`. |
| Unnegotiated `mode = 3` stream | Connection protocol error (code `1`). |

---

## 7. Bad-Input Vectors Required Before Promotion

Per [`docs/extensions.md`](../../extensions.md), before promotion `x-striped` requires:

1. **WAN / high-BDP measurements** (#34) comparing single-stream Mode 0 (2 MiB window), `x-striped` (4–16 streams), and `bao_ranges` on 1 GiB+ unhashed files (measuring both time-to-completion and memory/disk I/O overhead).
2. **Two independent implementations** (Rust and Python) exchanging striped files in both directions.
3. **Schema (`x-striped.schema.json`) and bad-input vectors (`striped-v2.json`)** covering:
   - `mode = 3` without `x-striped` negotiated -> protocol error (code `1`);
   - `mode = 3` with `flags != 0`, `body_len == 0`, or `body_len == UNKNOWN` -> protocol error (code `1`);
   - out-of-bounds stripe (`offset + body_len > size`) or unaligned middle stripe -> stream stopped (`0`), not written;
   - overlapping stripe -> stream stopped (`0`), verified data untouched;
   - swapped stripe payloads (valid bytes, wrong `offset`) -> `stripe_blake3` mismatch -> retried / failed;
   - all stripes pass `stripe_blake3`, but `x-stripe_done.blake3` disagrees with whole-file BLAKE3 -> partial deleted, `"hash_mismatch"`;
   - `x-stripe_done` sent twice or `x-stripe_retry` with unsorted/overlapping/empty `stripes` -> malformed (code `1`).
