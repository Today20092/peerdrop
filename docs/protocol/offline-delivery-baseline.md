# What happens when the other device is offline?

Both devices need to be online at the same time for a PeerDrop transfer. The internet can be
offline if they still have a permitted path to each other. An invitation carries no queued file.
A push waits for a receiver. In a [fetch](peerdrop-v2.md#69-fetch), the recipient starts later,
while the sender is still hosting the share or has resumed hosting it.

## Words a sender can use

| Word | Evidence needed |
| --- | --- |
| Available | Local description only. The sender is hosting the current share. It says nothing about reachability, permission or delivery. |
| Transferred | Local byte count only. Writing the final byte proves no result at the other end. |
| `received` | [§6.8](peerdrop-v2.md#68-complete-and-results) item result. Every byte passed verification but the receiver cannot confirm the save, as with a browser download. |
| `saved` | §6.8 item result. The verified item has its final name and durable storage. A later deletion does not change what was reported. |
| Unconfirmed | Sender's local conclusion when the result is missing. The CLI can say `unconfirmed`. It is never a status in `complete`. An [§9.5](peerdrop-v2.md#95-delivery_check) answer of `unknown` leaves that uncertainty in place. |

## Direct push and hosted pull

The tests below are in [test_v2_receipt.py](../../interop/python/tests/test_v2_receipt.py) unless
linked separately. See the [restart and receipt results](../audits/2026-12-26-ecosystem.md#verification). A gap means that this index has no direct end-to-end test for that condition.

| Event | Direct retry | Sender-hosted fetch | Rule and evidence |
| --- | --- | --- | --- |
| Recipient absent | Keep the source and delivery record. No successful receipt. | Leave a share available until the recipient initiates. | §6.8–9. No dedicated long-absence test. |
| Sender shuts down | Stop. Resume from the same home after reconnecting. | No new bytes while the host is down. The recipient needs the share to be served again. | [§9.3–4](peerdrop-v2.md#93-what-the-receiver-remembers). `test_a_fetch_after_a_crash` covers a recipient crash. Sender downtime remains separate. |
| Grant expires | For a token-bound retry the grant must still be valid. | Recheck authorization before revealing the offer. A missing or changed delivery can require a new use. | [§8.2–4](peerdrop-v2.md#82-tokens), §6.9. Expiry while both devices are away is untested here. |
| Storage fails | Respect a refusal or failed item. Resolve space before any permitted retry. | The fetching device is the receiver. It cannot claim a save after a failed write. | §6.4, §6.8. [test_a_failed_write_says_that_the_drive_is_full](../../interop/python/tests/test_v2_room.py) covers a failed write. |
| Acknowledgement lost | Keep uncertain items unconfirmed. If both peers negotiated delivery, check by ID. | A serving sender can lose the result even after the recipient saved the file. | §9.3–5. `test_a_crash_around_the_final_name`, `test_the_sender_may_ask`. |
| Later reconnect | Reconcile an active or ended attempt before a retry. Keep identity, delivery ID and target. | Continue the old delivery if still offered. Inspect a new delivery before accepting it. | §6.9, [§9.4](peerdrop-v2.md#94-deliveries-and-retries). `test_a_fetch_after_a_crash`, `test_a_delivery_goes_on_in_another_folder`. |

## A worked timeline

1. The recipient is away. The sender offers a one-use share. Only availability is known.
2. Both reconnect. The recipient fetches, accepts and saves the item. The recipient process
   stops after the final name appears but before it records the result.
3. With the original home, the recipient opens the same share again. In
   [the crash test](../../interop/python/tests/test_v2_receipt.py#L121-L149) the outcome is one
   file, one grant use and a confirmed save. A changed or forgotten share has no such promise.
4. In a separate [sender query test](../../interop/python/tests/test_v2_receipt.py#L226-L248),
   the original sender sees stored results across pages. A different peer or a forgotten record
   yields `unknown`. This query is read-only. It cannot restore a missing receipt by itself.

If a check is unavailable or inconclusive, [follow the CLI recovery instructions](../commands.md#give-it-to-an-ai-agent).
Ask before risking another copy. A changed source needs a new delivery ID. Retention is bounded.

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_v2_receipt.py::test_a_fetch_after_a_crash interop/python/tests/test_v2_receipt.py::test_the_sender_may_ask
```

## Questions for [the offline decision](https://github.com/Today20092/peerdrop/issues/184)

How many users need delivery without any online overlap? Who can retain data and for how long?
What would cancellation, expiry and deletion promise? What evidence could justify each receipt?
The current tests establish no answer for an intermediary holding files.
The [proposed decision](../adr/0002-offline-delivery.md) separates a provider's upload
acknowledgement from evidence of a recipient's save and lists the cases for a future trial.
