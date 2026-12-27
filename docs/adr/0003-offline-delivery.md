# Try holding on a chosen device and defer third-party storage

**Accepted for a design experiment on 2026-12-27** ([maintainer decision on #184](https://github.com/Today20092/peerdrop/issues/184#issuecomment-8127668032)).
Keep [direct retry and sender-hosted fetch](../protocol/offline-delivery-baseline.md)
as the defaults. When the endpoints never overlap, explore [temporary holding on a
user-chosen peer](../protocol/extensions/x-peerdrop-hold.md), off by default.
The holder must overlap with each endpoint in turn. Defer third-party and cloud storage.
A storage service would need
separate approval from both parties, an operator and new evidence of delivery that an upload
alone cannot supply. Nothing here adds a service, account, capability or v2 release gate.

## Considered options

| Choice | When it helps | Who pays and what can fail |
| --- | --- | --- |
| Retry directly | Both peers can reconnect later | Sender retains the original bytes and job state. A changed source, expired permission or lost receipt can require a decision. |
| Let the recipient fetch from the sender | The sender can host, including on an existing owner-operated device | Host supplies disk, power, uptime and bandwidth. It must still be reachable when the recipient asks. Preserve the intended version separately. |
| Hand off to a chosen peer | The phone can reach the desktop today and the desktop can reach the recipient tomorrow | The desktop owner supplies space, power and a second transfer. A lost desktop can lose the only available copy. |
| Temporary storage on a separate self-hosted system | The parties never overlap but agree on a trusted operator | Operator owns patching, capacity, egress, backups, deletion and incident response. Losing that host can lose availability or its records. |
| A provider explicitly chosen by both | The parties need a time-limited pickup window and accept that provider | They also accept provider visibility, service outages, cost, abuse response, retention and jurisdiction. Neither party can force erasure of copies already made. |

**Why defer providers.** A user-operated peer addresses the gap without adding a service.
We lack a measured need for a provider, an accountable operator and independent review.
A payload relay forwards live
traffic. A meeting service introduces endpoints. Neither has permission to keep a file.
Neither a failed direct attempt nor a previous provider choice can opt someone into storage.

## What Waft's holder can add

In [Waft's `x-hold` experiment](https://github.com/Today20092/waft/blob/2b5c9163f48ab8d43f824c2f5d2a0ec04331e499/docs/protocol/x-hold.md),
an agreed third device can keep a sealed copy while the recipient is away. The sender
can then go offline. Direct retry and sender-hosted fetch still need an overlap. A holder
avoids a shared provider, but its owner still supplies disk and uptime. Assume the holder
can observe the parties, transfer size, timing, expiry and copies. Its acceptance is a
handoff. Only the intended recipient can confirm the final result.

* **Reusable work to evaluate.** Negotiate each operation on a persistent session.
  Check holder capacity and permission before transfer. Keep the original deadline when
  copying, recheck the destination before retrieval and track each outstanding copy.
  Cancel even an uncertain handoff. Distinguish a declined offer from an unanswered one.
  Reconcile duplicates and missing receipts across restarts before asking again.
* **Application decisions.** The user chooses eligible devices, who may use their space,
  retention and per-contact limits, notifications and history. Keep that policy outside
  the common API under [ADR 0001](0001-public-transfer-api.md). Waft's choices for
  [holding and expiry](https://github.com/Today20092/waft/blob/2b5c9163f48ab8d43f824c2f5d2a0ec04331e499/docs/protocol/x-hold.md#L53-L61)
  impose no PeerDrop default. Revoking a holder cannot recall a copy already received.
* **An ordinary peer.** When either greeting lacks the requested operation, do not
  send it. Report holding as unavailable and keep the job local. A normal, separately
  authorized transfer can still run. [Five offline checks](../../interop/python/tests/test_offline_handoff.py)
  show the Python peer accepts the additional names in a greeting, retains its shared
  capabilities and refuses the corresponding unnegotiated messages under
  [§11.7](../protocol/peerdrop-v2.md#117-an-apps-own-experiments).

**Can another app implement it from the text alone?** The text describes a trial.
Independent compatibility remains unproven. Waft and its own holder are one project.
Before adoption, have a second team work from the text alone. Publish examples for
split metadata at the negotiated control limit, a delayed cancellation, competing copies,
mixed-version expiry and a lost final reply after restart. Show both directions and
recipient evidence for each item. Keep [Waft's adoption](https://github.com/Today20092/waft/issues/843)
separate from the independent review and [promotion decision](../extensions.md).

## What the two parties would have to approve

* Before accepting bytes, name the provider, recipient, maximum size, expiry, retrieval
  limit, who pays and where a copy may be retained. A recipient already offline would need
  a distinct, current authorization established beforehand. If it cannot be verified,
  leave the data with the sender. Pairing or an [inbox grant](../protocol/extensions/receive-grants.md)
  by itself is insufficient. Recheck before retrieval and local storage.
* Require a separate route decision for both legs. Never treat a storage endpoint as a
  permitted relay or infer permission from a route policy. The proposed first study excludes
  restricted routes until there is an explicit mapping for them.
* Treat the operator as able to correlate accounts, addresses, timing, volumes, repeated
  reads and deletion requests. Require an independent assessment of confidentiality,
  recipient binding, integrity, metadata disclosure and recovery before designing a wire
  mechanism. File names, contents, bearer links and peer secrets have no place in logs.
* Set ceilings on active uploads, object count, retained bytes, request rate, partial uploads,
  downloads and daily spend. Reserve capacity before upload. Fail closed when quota is
  uncertain. Plan abuse reporting, cancellation, cleanup of abandoned uploads, storage
  alarms and an emergency stop. Require an owner for each and publish the retention schedule.
* Deny new access at expiry or confirmed revocation. A pending stop during an outage is
  **pending**. Distinguish an operator's deletion acknowledgement from eradication of
  backups, caches and recipient copies. Keep dispute records minimal and time bounded.

A sizing example, purely arithmetic. At 50 uploads of 1 GiB a day, retained for the full
48 hours, steady-state storage is about 100 GiB before replicas. One retrieval per upload
moves 1,500 GiB out in 30 days. A full second download doubles the outgoing bytes.
Budget for stored GiB-months, request counts, outgoing GiB, replicas and operator time
separately. Set a hard limit before making a cost promise.

## What the sender can honestly show

These are proposed observations, never new values in a v2 `complete` message. Track service
availability and recipient results **separately for each item**. Expiration of a remote copy
cannot undo a confirmed save. An upload offset, as in [tus](https://tus.io/protocols/resumable-upload#upload-offset),
can help reconcile an unfinished upload only.

| Evidence or event | Service copy | Recipient result and next step |
| --- | --- | --- |
| Recipient offline with no prior approval | Absent | Keep the job local. No service request. |
| Interrupted upload | Partial up to a checked offset | Unknown. Resume only with permission and the same source. |
| Provider accepted all bytes | Available until expiry | Awaiting pickup. Never display `saved`. |
| Provider or network unavailable | Unknown or last-known state | Keep existing evidence. Bound retries and recheck status before sending again. |
| Retrieval started or provider reports a download | In use or consumed | Unknown. A provider cannot attest to the recipient's final write. |
| Recipient is out of space | Follow the agreed expiry | Record storage failure when confirmed. Retry only after space, authority and identity are rechecked. |
| Recipient confirms verified bytes but its store cannot confirm commit | Independent of the local result | At most `received`. A browser handoff cannot become `saved`. |
| Recipient confirms durable storage of the matching item | Release according to policy | `saved` only with independently verifiable recipient evidence. |
| Receipt lost or ambiguous | Any | Unconfirmed. Reconcile the same delivery first. Stop for a human if a duplicate is possible. |
| Duplicate retrieval request | Recheck remaining permission | Reuse a confirmed matching result. Never create a second copy just because the service retried. A changed source needs a new delivery. |
| Expired, revoked or deleted from service | Closed to new access when confirmed | Preserve known results. Unknown stays unknown. Stop further retrievals. |

[Recovery #178](https://github.com/Today20092/peerdrop/issues/178) owns duplicate handling
and ambiguous receipts. [Storage #179](https://github.com/Today20092/peerdrop/issues/179)
owns reservations and the [commit boundary](../bindings/storage.md).
[Consent #181](https://github.com/Today20092/peerdrop/issues/181) owns local permission.
A future provider must meet all three. Today's delivery query does not query a provider.

## Evidence needed before a provider trial

The following tests exercise present-day peers only. All 5 negotiation and 13 storage
and recovery cases passed on 2026-12-26, including missing space and read-only reconciliation.

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_offline_handoff.py -W error
uv run --frozen --project interop/python pytest -q interop/python/tests/test_v2_room.py interop/python/tests/test_v2_receipt.py -k 'a_failed_write_says or the_room_comes_back or a_crash_around or a_fetch_after or the_sender_may_ask or delivery_goes_on or two_transfers_that_fit_only' -W error
```

Before a trial, document the unmet no-overlap use case, owner, jurisdiction, threat model,
deletion policy, abuse process and cost ceiling. Commission independent privacy and security
review. Require a separate maintainer-approved, opt-in experiment and exercise the table
using generated files, including an outage halfway through revocation. Keep live transfer
usable without the provider and follow [the extension process](../extensions.md).
