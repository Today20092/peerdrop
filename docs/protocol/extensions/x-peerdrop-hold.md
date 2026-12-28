# Holding a file on a chosen device

**Draft for [#184](https://github.com/Today20092/peerdrop/issues/184), 2026-12-27.**
[ADR 0003](../../adr/0003-offline-delivery.md) accepts the experiment. Nothing here is
implemented, reserved or required for v2.0. The [v2 specification](../peerdrop-v2.md)
still governs every ordinary transfer. See [alternatives and precedents](../../research-holding-2026-12-27.md).

## The promise to the sender

A phone can go offline after its chosen desktop confirms that it can deliver a
sealed file without the phone. The desktop needs to be reachable by each endpoint
at different times. Only the recipient can say the original file was saved.

| A 10 GB video | What the phone can say | What happens next |
| --- | --- | --- |
| Desktop has exactly 10 GB free and the sealed file needs more | Keep the phone online | Decline before reading the video. Direct sending still works. |
| Desktop has the room and has stored 5 GB when Wi-Fi drops | Copy interrupted | Keep the original. Resume on reconnect after checking the partial copy. |
| The recipient accepts directly at 5 GB | Sending directly | Stop feeding the desktop. Keep its partial briefly in case the direct transfer breaks. |
| The desktop confirms a complete hand-off first | Held on Desktop until the displayed deadline | The phone may disconnect. The desktop can offer the file later. |
| The recipient saves it but the reply is lost | Save unconfirmed | Ask for the same result again. Never save a second copy just to get a reply. |

These are test expectations. A holder can lose data or go offline.
Keep originals under the owner's normal policy. Holding offers no backup guarantee.

## Smallest useful trial

One known-size, reopenable file, one sender S, one holder H and one recipient
device R. An album uses independent items with separate outcomes and quota accounting.
No atomic album, delegation to another holder, public directory, intermediary
sign-in, permanent sync or provider fallback. Direct retry and sender-hosted fetch
cover peers that can overlap. A relay carries live traffic and gains no storage rights.

Before S goes away, the apps must already know how H and R can contact each other
using an allowed route. Use existing authenticated sessions and peer discovery.
H initiates pickup when R is reachable. No assumption that an offline R received a
link from S. If all three cannot establish the following permissions, keep the job local.

- S explicitly chooses H and R. H authorizes S to use a bounded amount of its storage.
- R has already authorized this S and H, with an expiry, size ceiling and permitted
  destination policy. All parties must be able to verify that authorization offline.
  A paired device, a greeting or an ordinary inbox grant alone is insufficient.
- Check current grants, identities, local blocks and route restrictions on each leg
  before reserving, resuming or releasing bytes. R still controls its final save.
  Refuse unverifiable authority or time. Offline revocation can take effect remotely
  only when learned or when the grant expires. Exclude routes whose policy cannot
  be enforced independently on both legs.

## Identity and sealing

Give the original delivery an opaque ID before reading the file. Use the original
sender, direct `delivery_id`, recipient, target and item ID as the common identity
for direct and held results. Use a fresh random `hold_id` per placement. Bind it to
S, H, R, that original identity, the immutable source version and the deadline.
A handle grants no access. Never key a delivery by file name, size or time.
Use the original v2 item identity for a competing direct offer. If R cannot
link both paths to the same authorized item, disable automatic standby pickup
and reconcile with the user. The holder never queries S's direct v2 record.

Each leg has its own stable v2 `delivery_id` for the numbered ciphertext item.
Retries on that leg get a fresh `transfer_id` and keep the same peer, delivery,
target and item (§9.4). A different peer starts a different leg. Never offer
a partial from one leg to another peer. Persist these bindings before sending.

Choose a **final sealed manifest** over deriving the handle from the complete
ciphertext as [Waft does today](https://github.com/Today20092/waft/blob/ff663e974f4fd8a3d07bab58e0faa0703fce0881/docs/protocol/x-hold.md).
A precomputed root would cost a full pass before upload. Instead:

1. Calculate the exact ciphertext length from trusted length and framing overhead
   with checked arithmetic. Ask for space before any content read or encryption.
2. Stream authenticated segments from a stable source with bounded buffers. Record
   enough protected state to reproduce identical ciphertext for that version after
   restart. If the source or sealing state cannot be proved unchanged, abandon the
   placement. Never encrypt changed input under reused segment key/nonce pairs.
   A one-shot stream, mutable file without a snapshot or unavailable phone permission
   can make this trial ineligible. Do not silently spool the file.
3. At EOF bind the final ciphertext digest, length, segment order and end marker,
   original identity, plaintext digest, file name, size, intended peers and deadline
   to sender-authenticated evidence. Keep names, plaintext digest, contents and
   decryption material inside the recipient-only envelope. H checks the outer
   commitment against what it actually stored. R verifies both layers and the
   complete plaintext before publishing. Losing S before finalization leaves a
   partial, even if every byte reached H.

This specifies requirements only. The envelope, grant, key recovery, canonical
signed bytes, domain separation and receipt format need an independently reviewed
profile and test vectors before use. A streaming cipher alone gives no guarantee
that reopening a source can reproduce an interrupted ciphertext safely.

## Proposed conversation

Use one new name, `x-peerdrop-hold`, distinct from Waft's `x-hold`. Enable only
by explicit choice. Both greetings on **each** participating leg must list it and
`multi_transfer`. Follow §11.7. One request per new control stream, at most one
reply of the same type, then finish. Never on stream 0 or inside a file operation.
A missing reply leaves the outcome unknown. Without negotiation, send no extension
message. Leave ordinary transfers available under their own consent.

Each request has `type`, `op`, `hold_id` and the original `sender` peer ID.
Replies echo those fields with a `state`. The authenticated session determines
the caller's role. Use §3.2 IDs, peer IDs, digests and integers. The following
names are proposed extension fields and states only. They add no v2 result codes.

| Operation | Caller and additional fields | Effect and reply |
| --- | --- | --- |
| `reserve` | S to H with `recipient`, `upload_id`, `sealed_bytes`, `expires_at_ms` and `grant_id` | Atomically charge quota and reserve space. Return `reserved` with `reserve_until_ms`, `full`, `denied` or the current state on replay. |
| Ordinary upload | S to H on a separate v2 operation | Bind the authorized peer and `upload_id` to the offer's `delivery_id`. Accept exactly one opaque file named `0` of the reserved size. H rechecks space and authority, verifies and durably stages it. |
| `commit` | S to H with `upload_id`, `sealed_blake3`, `envelope`, `proof` and `standby` | Check stored file, sender evidence and deadline. Persist the file and recovery record before answering `held` or `standby`. Incomplete data stays `partial`. |
| `activate` | S to H | Move a complete standby to `held`. Only an active holder can offer pickup. |
| `present` | H to R with `pickup_id`, original reservation fields, commitment and envelope | R verifies sender, audience and deadline, then checks its delivery record. Return `ready`, `busy`, `denied` or an existing signed result. Silence never means refusal. |
| Ordinary pickup | H to R on a separate v2 operation | Bind `pickup_id` as above. R reserves working and final space, asks for consent as needed and accepts the matching offer only. Verify, decrypt and commit under [storage rules](../../bindings/storage.md). |
| `result` | R to H, then H to S with unchanged `receipt` | Persist before acknowledging `recorded`. Retry a lost reply. S verifies R's signed result even when H forwards it. |
| `status` | S to H, or H to R for a known presentation | Read only. Return the current placement or matching receipt, otherwise `unknown`. Never initiate a transfer or extend expiry. |
| `stop` | S to H, including before an uncertain commit | Block new work, cancel pending work, remove staged data and persist a terminal record. Reply `stopped` only after local cleanup, otherwise `pending`. |

For example, the phone can send this request on an already authorized session
after a lost commit reply. The desktop reads its durable record and replies on
the same stream. No bytes move and no one has claimed that R saved the video.

```json
{"type":"x-peerdrop-hold","op":"status","hold_id":"trial-01","sender":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}
```

```json
{"type":"x-peerdrop-hold","op":"status","hold_id":"trial-01","sender":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","state":"held","expires_at_ms":1800000000000}
```

An extension reply never replaces a v2 `accept`. Require the matching offer on
the same session after reservation or presentation, repeating that step on
reconnect. Reject mismatched, extra or unsolicited items. Suppress names, previews,
paths, timestamps and other plaintext hints in outer offers. A transport-level
`saved` at H refers only to the opaque file. It cannot complete the original job.

### Limits for the first trial

- One outstanding writer per placement and leg. One frame per request or reply,
  including evidence, bounded by negotiated `max_control_bytes` (4,096 to 65,536).
  No metadata splitting in this revision. Require standard padded base64 for
  binary fields. Check encoded and decoded bounds before allocation. If a proof
  cannot fit, decline that path without sending file data. Check again at pickup.
- Proposed ceilings, subject to measurement: 30 days from first reservation for
  the original deadline, 15 minutes idle for partials and 60 seconds for a standby
  heartbeat. Unix milliseconds for deadlines. The earliest applicable grant, local
  retention limit or sender deadline wins. Report the effective deadline on
  reservation and commit. Only verified progress renews partial idle time. A query,
  restart or retry cannot move the original deadline.
- H sets finite per-sender and total byte, active job, request, retry, download
  and egress limits. Count partials, metadata and reserved space once. Apply
  backoff with jitter and stop at expiry. Refuse overflow, stale grants and
  unknown capacity. Recover accounting before reopening after a crash.
- Reject invalid transitions and conflicting reuse of an ID without modifying
  the record. Apply §§3.2–3.3 to malformed frames. Unknown operations grant
  nothing. Do not reveal whether a placement exists to unauthorized callers.
  Rate-limit failures. Avoid filenames, grants, handles and peer secrets in logs.

## Races and recovery

**Direct acceptance halfway through.** Stop reading for H immediately. After
upload acceptance use §6.6 `pause` when negotiated. Otherwise cancel the whole
upload under §6.7 and reconcile its outcome. A paused prefix remains charged
until its idle deadline. On direct failure revalidate and resume, or reserve
again if the partial was removed. On direct save send `stop`, including to an
unconfirmed holder. Never delete a committed recipient file.

**The hand-off wins the race.** While a direct offer is outstanding, commit as
standby. S renews suppression with a repeated identical standby commit while the
direct attempt is live. On direct failure S activates it. After a missed heartbeat
H can present it when authorized, even if S went offline. Never turn a held
copy back into standby on replay. R serializes direct and held attempts against
one durable original item record before prompting or writing. If one is in
progress, answer busy. Reuse a verified matching save, suppress a declined
attempt, and ask again only on explicit new consent. When identity or evidence
is ambiguous, wait for reconciliation. Do not assume identical names mean
identical files. A restart cannot promise exactly-once delivery.

**Interruption on either leg.** Keep verified ciphertext prefixes in private
storage. Use §7.2 `offset` and `prefix_blake3` computed from current bytes.
The source may need to reread and regenerate the prefix. A mismatch restarts
at zero under §7.2. Use §7.4 ranges only with negotiated `bao_ranges`, known
size and an offered digest, typically on pickup. Do not invent another chunk
protocol. Budget for ciphertext plus plaintext staging at R unless the reviewed
implementation can safely reduce it. A full R reports storage failure and H
retains its copy only within the agreed limits.

**Results and deletion.** R records intent, commit and result in §9.3 order.
Its signed receipt binds the original identity, intended device, matching content,
attempt and outcome. Protect sensitive result fields from H. Distinguish
`received`, `saved`, explicit decline and failure. Only evidence of the matching
durable save establishes `saved`. A direct result uses existing v2 evidence.
Give H a verifiable instruction to retire the placement without revealing
plaintext details. After a verified save or terminal refusal stop further delivery, delete held
bytes and retry forwarding the receipt. Keep minimal result and stop records
through the authorized reconciliation window, bounded by the original deadline.
Ignore late attempts to resurrect a stopped placement. If a stop races an
unseen reservation, retain a bounded denial for that sender and ID through
the maximum replay window. Fail closed if that record cannot be kept.

At expiry or known revocation block new access, stop active work and reclaim
space. An offline stop remains pending. A deletion acknowledgment cannot recall
bytes already disclosed or prove erasure on a dishonest desktop. Preserve any
confirmed save. Lost evidence stays unconfirmed even after expiry. H sees the
parties, times, ciphertext size, retries and route metadata. It can withhold or
discard files. It must never gain plaintext or the ability to forge a save.

## How to decide whether to build it

The public PeerDrop host interface should let any app supply an eligible source,
choose a holder, apply grants and quotas, observe placement separately from
recipient results, pause, activate, reconcile and stop. The app owns device
selection, notifications, retention preferences and history. Demonstrate this
from a standalone client before [Waft adoption](https://github.com/Today20092/waft/issues/843)
of a released interface. A second replica would require explicit authorization
for each copy, separate accounting and cancellation, the same original deadline
and one recipient result. Defer it until one holder works.

1. Review the sealing profile, access model, retention and direct/held identity
   mapping externally. Resolve unavailable source snapshots, replay windows and
   devices with uncertain clocks. Publish review findings before enabling use.
2. Produce exact schema, positive and negative vectors, conformance cases and
   independent Rust and text-only Python implementations together. Swap roles
   on both legs. Test absent capability, old Waft names, minimum frame size,
   oversized proof, wrong audience, forged receipt, expired grant, stale replay,
   simultaneous reservations, corrupt prefix, altered source and abrupt restart
   before and after each durable write.
3. Run the table above with generated empty, one-segment, boundary and 10 GB
   files. Interrupt each leg at 50%, power off S after hand-off, restart H and R,
   lose each reply and repeat stop during an outage. Verify one final file, its
   digest, no premature success, bounded expiry and reclaimed quota. Repeat with
   direct acceptance just before and just after commit and with R out of space.
4. Compare direct, sender-hosted and held transfers on the same phone, desktop
   and network. Publish peak extra disk and memory by device, source rereads,
   bytes per leg including retries, time to safe disconnect, energy and recovery
   time. Fail the phone goal if spare storage grows by a full encrypted copy.
   Check ordinary transfers still work with every holder disabled. Follow the
   [promotion rules](../../extensions.md#promote-it) separately.
