# Who may leave a file without another prompt?

**Recommendation for [#181](https://github.com/Today20092/peerdrop/issues/181) · awaiting a maintainer decision.**
Keep today's prompts. If unattended receipt is needed, review a separate, receiver-owned
permission for one verified peer and one destination. First check how far an existing
[scoped token](../peerdrop-v2.md#84-what-an-issuer-can-limit) with an explicit acceptance
policy already goes. Defer a new PIN flow. No permission, protocol or CLI change is approved here.

## Separate finding, recognizing and accepting

Discovery supplies a contact hint. The transport proves which endpoint answered. Recognition
can supply a familiar label. [§9.1](../peerdrop-v2.md#91-who-may-offer) determines who may
ask. Only a person's answer or a separate valid authorization can permit a write. Every row
requires a permitted route and ordinary storage checks. Read the table from the receiver's
point of view.

| Situation | Decision today | Proposed unattended decision |
| --- | --- | --- |
| Stranger, local, receiver visible | Ask once per offer | Ask |
| Stranger elsewhere or receiver hidden | Refuse | Refuse |
| Familiar name, subnet, sighting, remembered but unpaired address, or PIN knowledge alone | Apply stranger rules | No extra authority |
| Verified paired identity | May offer on allowed paths, still ask | Ask without an eligible separate grant |
| Removed pairing, no other authority | Refuse even on the LAN | Refuse and disable related unattended grants |
| Token-free QR invitation | The address identifies a destination to contact. Ordinary prompt rules apply. | Same |
| One-use invitation with its own valid token | Enforce its destination, use and ask policy. Never spend it for discovery. | No ongoing permission after that delivery |
| Explicitly opened one-use spoken-code session | Disabled by default. Use the session's consent rules, never directory-wide trust. | Never create a standing grant from the session |
| Separate token after unpairing | A matching token can still work. Revocation of that token is separate. | Preserve that distinction and show remaining grants |
| Proposed standing grant, exact scope matches | This proposed record does not exist | Reserve and accept only the named selection after all checks |

## A possible permission screen

A separate **Allow unattended receipt** action should show the authenticated device, one
dedicated inbox, permitted routes, end time, maximum file count, per-file bytes, total bytes
and number of deliveries. Require positive, finite limits and confirmation by the receiver.
For the first trial restrict it to `local_only` and regular files of known size. No opening,
execution, replacement, symlinks, clipboard action, other folder or automatic enrollment.
Do not offer it if the host cannot enforce those constraints. Cancel leaves no grant.

Keep grants in a separate list from contacts. Show remaining uses, bytes, expiry, destination
and last decision there. Show active unattended receives and a **Stop and revoke** control.
Narrowing takes effect immediately. Widening, renewal, a changed device key or a replaced
destination requires a new decision. Unpairing suspends any dependent standing grant.
Give the user a separate option to revoke existing tokens. Never revive an old permission
on re-pairing, restore or reinstall.

## Cases a reviewer should walk through

| Input or interruption | Required result of a future trial |
| --- | --- |
| Wrong peer, wrong folder, replaced directory or changed root | Refuse this grant. Never substitute another inbox, name or key. |
| Missing size, unsupported kind, over cap, expired, exhausted or revoked | No unattended write. State the reason locally. Do not retry as a stranger. |
| Two offers race for the last use | Reserve file slots, bytes, uses and storage together before acceptance. One can win. Return busy while reserved. After spend, refuse a new delivery. |
| Crash during acceptance | Persist the decision and counters before sending acceptance. Reconcile by grant, peer, delivery and item before retry. Charge once. Never restore an uncertain allowance. |
| Same delivery with changed content, path or selection | Stop and require review. A retry cannot expand the original scope. |
| Receiver offline when revoked on that receiver | Persist the stop locally first. Invalidate open prompts. On restart check it before accepting or resuming anything. |
| Another device requested revocation but this receiver is offline | Show pending on that device. Do not claim a remote stop. Defer shared grants. A design that requires synchronized authorization must refuse stale state. |
| Unreliable clock or lost grant database | Suspend unattended acceptance until state and time can be verified. No reset of expiry or counters. |
| Network changes after selection | Recheck route before data and final commit. Stop a disallowed path, with no public fallback. |
| Stop, expiry or unpair while data is arriving | Stop new writes under this proposed permission. Quarantine or clean unfinished items under storage policy. Preserve previously committed results. An existing token keeps its own §8.4 semantics. |

For [the application interface](../../bindings/application.md#lifetime-and-order), show
**consent required** for an open `offered` event or CLI `asked`. A prompt ID belongs only
to that pending decision. An unattended agent stops and returns control to the user.
For a refusal, end once with `declined` and preserve the actual reason, including
`user_declined`, `no_answer` or `unauthorized`. Never synthesize an approval click.
The catalog lacks a distinct grant-based acceptance event. Review that representation,
its versioning and the minimum audit fields before adding this path. Do not put identities,
folder names or authority in telemetry.

## Why defer LAN PIN entry

[LocalSend's preparation step](https://github.com/localsend/protocol/blob/62bd3406ec80d62f2ed46269cdc06c4dcc391083/README.md#L151-L157)
makes a PIN prompt easy to understand. A shared, reusable number cannot by itself name
the intended sender, destination or lifetime. Never put a PIN in a URL, log, command line
or grant record. A one-use [spoken code](../peerdrop-v2.md#112-meeting-by-code-x-short-code-and-x-pake-pair)
already has bounded attempts, a deadline and separate endpoint state. A reusable PIN would
need its own review of entry, recovery, sharing, revocation, accessibility and abuse handling.
Prefer the explicit grant screen if repeated prompts are the problem.

## Evidence and gate

```sh
uv run --frozen --project interop/python pytest -q -W error interop/python/tests/{test_v2_pair,test_v2_pair_consent,test_v2_grant_limits}.py
PEERDROP_CLI=/absolute/path/to/peerdrop uv run --frozen --project interop/python pytest -q interop/python/tests/test_app_contract.py -W error
```

The [live prompt tests](../../../interop/python/tests/test_v2_pair_consent.py) observe
no file or partial before approval, decline, timeout, an accepted offer, unpairing, a separate
valid token and its revocation across restarts. The [pairing scenarios](../../../interop/python/tests/test_v2_pair.py)
include a change during an offer or a blocked read. The application checks exercise
refusal and cancellation. They establish the **current** boundary only.

### What an existing push token can do

The [scoped token tests](../../../interop/python/tests/test_v2_grant_limits.py)
run two Python peers with a paired sender and a dedicated inbox. A human
decision is still required by the receiver's application. The first offer stays
at its prompt while a second delivery arrives. Run the same cases with one use
remaining, then separately with a budget of five bytes.

| Step | Expected result under [§8.4](../peerdrop-v2.md#84-what-an-issuer-can-limit) |
| --- | --- |
| Grant names another peer, has expired or cannot cover the item | Respectively `token_invalid`, `token_expired` or `token_used_up`. No prompt or file. Pairing supplies no fallback. |
| First delivery awaits a decision | The other delivery sees `busy`. Only the first offer prompts. Neither writes bytes. |
| Decline the first offer | Release its reservation. A new delivery of the same size needs its own answer. |
| Approve one offer and restart | The same delivery can recover the saved result. No additional file or prompt. A new delivery sees `token_used_up`. |
| Reuse the delivery with a different digest at the same length or a valid grant for another folder | `delivery_conflict`. The single saved file remains in the original inbox. |
| Choose only the two-byte item from a five-byte offer, then restart | Three bytes remain. A four-byte offer is too large. The skipped three-byte item fits in a fresh delivery with a fresh prompt. A further byte is refused. |

Keep these existing limits when evaluating unattended receipt. This exercise
does not give the application automatic approval, per-file limits, a stable
directory handle or permission to follow a network change. In particular,
token expiry today is checked at proof time. Do not promise the stronger
mid-transfer stop in the proposal above.

A maintainer must choose whether to pursue the grant-only design. Keep the PIN and any new
access mechanism disabled until an independent reviewer has assessed it, both peers and the
kit cover the trial table, and the [extension decision](../../extensions.md) is recorded.
The [pairing review](../pairing-review-index.md) is separate.
