# Defer third-party storage for offline delivery

**Proposed, awaiting the maintainer's decision for [#184](https://github.com/Today20092/peerdrop/issues/184).**
Two peers sometimes cannot be online together. Keep [direct retry and sender-hosted fetch](../protocol/offline-delivery-baseline.md)
as the default options and defer storing a delivery elsewhere. A storage service would need
separate approval from both parties, an operator and new evidence of delivery that an upload
alone cannot supply. Nothing here adds a service, account, capability or v2 release gate.

## Considered options

| Choice | When it helps | Who pays and what can fail |
| --- | --- | --- |
| Retry directly | Both peers can reconnect later | Sender retains the original bytes and job state. A changed source, expired permission or lost receipt can require a decision. |
| Let the recipient fetch from the sender | The sender can host, including on an existing owner-operated device | Host supplies disk, power, uptime and bandwidth. It must still be reachable when the recipient asks. Preserve the intended version separately. |
| Temporary storage on a separate self-hosted system | The parties never overlap but agree on a trusted operator | Operator owns patching, capacity, egress, backups, deletion and incident response. Losing that host can lose availability or its records. |
| A provider explicitly chosen by both | The parties need a time-limited pickup window and accept that provider | They also accept provider visibility, service outages, cost, abuse response, retention and jurisdiction. Neither party can force erasure of copies already made. |

**Why defer.** We have evidence for the first two choices. We lack a measured need for the
other two, an accountable operator and independent review. A payload relay forwards live
traffic. A meeting service introduces endpoints. Neither has permission to keep a file.
Neither a failed direct attempt nor a previous provider choice can opt someone into storage.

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

## Evidence needed to reopen

The following tests exercise present-day peers only. All 13 selected cases passed on
2026-12-26, including crash recovery, missing space and read-only reconciliation.

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_v2_room.py interop/python/tests/test_v2_receipt.py -k 'a_failed_write_says or the_room_comes_back or a_crash_around or a_fetch_after or the_sender_may_ask or delivery_goes_on or two_transfers_that_fit_only' -W error
```

Before a trial, document the unmet no-overlap use case, owner, jurisdiction, threat model,
deletion policy, abuse process and cost ceiling. Commission independent privacy and security
review. Require a separate maintainer-approved, opt-in experiment and exercise the table
using generated files, including an outage halfway through revocation. Keep live transfer
usable without the provider and follow [the extension process](../extensions.md).
