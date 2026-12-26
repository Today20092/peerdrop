# Should a service help two devices meet?

**Proposal for [#187](https://github.com/Today20092/peerdrop/issues/187). Defer a public service.**
First review a small, explicitly selected private service on paper. This is a synthetic
walkthrough and budget for that review. It defines no new access flow, server API, schema or
code format. [Existing code and pairing experiments](../pairing-review-index.md) remain off.

## Agree on one place before any lookup

Both users would separately select the same preconfigured service and namespace, such as
their organization's file transfer group. Show the owner and group locally, separate from
the secret entry screen. Use an administrator-provisioned entry or a setting each owner
confirmed. No directory lookup, code-derived hostname, automatic enrollment, relay-list
import or opportunistic search. The two people can compare the selected names before
continuing. The service does not get a list of available alternatives.

Recheck [route policy](../peerdrop-v2.md#5-route-policy) on each device **before DNS,
registration or lookup**, again before dialing, at negotiation and on every path change.
The stricter combination wins. Treat a service as public unless that device's owner listed
it. Even a private entry needs permitted resolution and transport. No implicit redirects.

* `local_only` uses the existing local method and makes zero service contacts.
* `private_only` may use only the named, owner-approved private service. If the devices
  disagree, say no compatible service. Never try a public service or ordinary DNS.
* `direct_only` may obtain permitted contact hints. All file bytes still require a direct
  path. A meeting does not open a payload relay.
* `auto` still requires an explicit choice. Public behavior in the [decision table](rendezvous-cases.md)
  is hypothetical. Outage, disagreement, cancellation, ambiguity and capacity limits all stop
  the operation. Offer a local meeting or a separately approved invitation when possible.

## Synthetic transcript

The short name and meeting place serve different purposes in the
[Magic Wormhole mailbox design](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/main/server-protocol.md#concepts).
For this proposal the service can supply a bounded route hint only. Letters below are
placeholders. No line is a message to send on a network.

| Elapsed | Event | Observation |
| --- | --- | --- |
| 0 s | Both select private service A, group G, permitted by both policies | No contact yet |
| 1 s | Receiver requests a free slot S in G for 600 s | One atomic reservation, absolute end at 601 s |
| 1 s | Another allocation races for S in G | Loser receives no invitation. It may request another free slot within its request budget. |
| 2 s | A caller selected the same service but group H | No match to G. No scan of other groups. |
| 3 s | Sender asks A for S in G | One candidate hint. Still no peer identity decision or file permission. |
| 4 s | Sender checks the permitted candidate | Endpoint rules govern the exchange. The operator receives no secret words. |
| 5 s | The meeting ends in use, cancellation or exhaustion | Remove hints immediately. Keep only the occupied marker until 601 s. |
| 6 s | A delayed reply arrives | Discard. No contact, offer, reuse or refresh. |
| 7 s | Service restarts | Restore occupied markers or suspend allocation until prior leases cannot overlap. |
| 600 s | A request tries to reuse S | Still occupied. No early reuse. |
| 601 s | Original deadline arrives | Expire and purge the marker. An old client operation remains terminal. |

Do not pick between two candidates claiming one slot. Stop, discard both answers and request
a fresh meeting from the users. A lookup cannot extend an expiry. If a client notices a
namespace mismatch or expired deadline before contact, it stops locally. Expiry learned from
the selected service stops the attempt just as firmly.

## Bounds for a future simulation

These are proposed load limits, not tested capacity or recommended public-service defaults.

| Resource | Trial ceiling and action at the limit |
| --- | --- |
| Namespaces and slots | At most four preconfigured groups per instance. Each has slots 1–999. Reserve a random free slot atomically within a group. At 999 active or held entries, return busy and issue no code. |
| Per slot | At most two 512-byte contact hints and 128 bytes of bookkeeping including occupied state. No message queue. Refuse excess before retaining data. |
| Stored service data | 4 × 999 × 1,152 = 4,603,392 bytes of logical slot data. Indexes, snapshots, allocator and connection overhead need a separate measured process limit. |
| Lifetime | Use the earlier of the endpoint deadline and ten minutes from registration. No extension. After uncertain restore, discard hints and hold allocations for the full possible outstanding lifetime using a reliable clock. Refuse on clock uncertainty. |
| Traffic | Propose at most 4 KiB per request or response, 64 requests in flight, 120 requests a minute globally and 6 per minute per source bucket. Bound buckets to 256. Refuse new work on overflow. Test shared-network fairness before rollout. |
| Waiting | One outstanding request per endpoint, 5 s maximum each, at most three service requests per side per meeting. No automatic retry after cancellation or a terminal answer. |

**Operator visibility.** Assume the operator observes source IP and port, server and group,
slot occupancy and number, timing, request type, contact hints (including addresses),
sizes, replies and repeated contacts. These can link users even without file bytes.
[Upstream privacy notes](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/main/security.md#ip-address-leakage-and-anonymity)
are a useful comparison. Keep words, pairing material, tokens, complete links, profiles,
filenames, contents and file metadata outside the service. No raw request or access logs.
Expire rate buckets after a minute, drop hints at close, retain only the minimum occupancy
state to the deadline and publish aggregate counters only. Review infrastructure logs,
backups, operator abuse handling and the impact of a malicious or unavailable service.

**Endpoint authority.** Service rate limits do not replace
[§11.2](../peerdrop-v2.md#112-meeting-by-code-x-short-code-and-x-pake-pair).
The existing endpoint counts attempts durably before proceeding, across all peers and
restarts. An interrupted exchange spends its attempt. Preserve the three-attempt cap,
one use even if the file transfer fails, expiry checks and refusal when state cannot be
stored. Neither a service restart nor another namespace resets those decisions. Pairing
still prompts. A [receive grant](receive-grants.md) would be a separate decision.

## What was actually tested

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_rendezvous_cases.py
uv run --frozen --project interop/python pytest -q interop/python/tests/test_v2_code.py -k 'lockout_and_restarts or kept_session_send_once or works_once_for_one_of_two'
```

The first command exercises the offline table with a fake mailbox and checks which contacts
were made. The second runs existing endpoint tests with generated inputs. Neither runs a
real service. The transcript, capacity, crash isolation and privacy controls remain design
assumptions. Ask maintainers to decide on the scope, operator and abuse plan first.
A later approved experiment needs a schema, generated acceptance and refusal fixtures,
cross-network Rust-to-Python and Python-to-Rust tests without a link, enforced route and
retention checks and a public [independent review](../../extensions.md) before promotion.
[Relay hosting](https://github.com/Today20092/peerdrop/issues/106) and
[relay policy](https://github.com/Today20092/peerdrop/issues/108) confer no such approval.
