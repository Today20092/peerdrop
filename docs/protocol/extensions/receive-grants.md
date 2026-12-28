# Who may leave a file without another prompt?

**Design for [#181](https://github.com/Today20092/peerdrop/issues/181) · direction accepted by the maintainer on
2026-12-27. Nothing is built.** This approves no protocol or command change, and no new way in
before [what must be ready](#what-must-be-ready-first). Line numbers below are from
revision [64df092](https://github.com/Today20092/peerdrop/tree/64df092c).

## The goal

Let chosen people, such as a relative's or a friend's phone, always drop files here. The
receiver picks each one, can say "until I turn it off", and can stop it at any time.

## What is decided

| Question | Decision |
| --- | --- |
| A standing grant for chosen people | Yes |
| How long | An end date, or until the receiver turns it off |
| When to build it | After version 2.0, and after [what must be ready](#what-must-be-ready-first) |
| `token create` | Stays as it is |
| A LAN PIN | No |
| Where from | Both. The local network is the default. **From anywhere** is a choice for each allowed device ([routes](#routes-local-network-or-from-anywhere)) |

The grant is a record on the receiver, for one paired `peer_id` and one folder. It has
no secret and is not on the wire, because the transport already proves who sends.

## What exists today

**PeerDrop already has an unattended grant: a scoped push token.**
[§8.4](../peerdrop-v2.md#84-what-an-issuer-can-limit) lets an issuer "ask a person each time,
or accept without asking". `peerdrop token create --into` accepts without asking unless you
give `--ask` ([tokens.rs:162](../../../crates/peerdrop-cli/src/tokens.rs#L162),
[serve.rs:435](../../../crates/peerdrop-cli/src/serve.rs#L435)).

| A token from the command today | Behavior |
| --- | --- |
| Destination | One folder, for good ([token.rs:188](../../../crates/peerdrop/src/token.rs#L188)) |
| Who | Anyone who has the link. `--first-peer` or `--peer` narrows it ([tokens.rs:171](../../../crates/peerdrop-cli/src/tokens.rs#L171)) |
| Expiry | 24 hours unless you say otherwise; `never` is allowed ([tokens.rs:58](../../../crates/peerdrop-cli/src/tokens.rs#L58)) |
| Uses and total bytes | No limit unless you give one ([tokens.rs:63](../../../crates/peerdrop-cli/src/tokens.rs#L63)) |
| Files per delivery, bytes per file | No token limit. Session limits still apply |
| Routes | No limit of its own. A token holder is not held to the local network ([serve.rs:376](../../../crates/peerdrop-cli/src/serve.rs#L376)). The `--route` of `serve` still applies |

The command cannot bind a token to a sender that uses the command with a link: each such
transfer has a new identity. Only a send to a paired peer ID uses the lasting identity
([transfer.rs:221](../../../crates/peerdrop-cli/src/transfer.rs#L221)). So "one verified
peer" cannot be expressed as a token for the command's own users
([commands.md](../../commands.md) says the same about `--peer`).

In the Rust library, the token's policy is advice to the application: `Host::incoming`
decides ([serve.rs:181](../../../crates/peerdrop/src/serve.rs#L181)). The command follows the
policy. The Python peer's tokens have no policy; it asks its application whenever one is set
([receive.py:514](../../../interop/python/peerdrop_py/v2/receive.py#L514)).

## Separate finding, recognizing and accepting

Discovery supplies a contact hint. The transport proves which endpoint answered. Recognition
can supply a familiar label. [§9.1](../peerdrop-v2.md#91-who-may-offer) determines who may
ask. Only a person's answer, or a permission that a person created, can permit a write. Every
row also needs a permitted [route](../peerdrop-v2.md#5-route-policy) and the ordinary storage
checks. Read the table from the receiver's side.

| Sender | Today | With the proposed grant |
| --- | --- | --- |
| Stranger on the local network, receiver visible | Ask once per offer | Same |
| Stranger from elsewhere, or receiver hidden | Refuse | Same |
| Recognized only: familiar name, subnet, sighting, remembered address, or knowledge of a PIN | Stranger rules | Same. None of these is authority |
| Another key with a paired peer's name | Stranger rules, and the prompt warns ([§11.3](../peerdrop-v2.md#113-pairing-x-pake-pair)) | Same. No grant follows a name |
| Paired peer, verified, no grant | May offer from anywhere, still asks | Same |
| Paired peer with a grant that covers the offer | No such record | Accept without asking, inside the grant only. Local network, unless the grant says from anywhere |
| Paired peer whose grant does not cover the offer | — | Ask, as without a grant |
| Unpaired (revoked) peer, no token | Refuse, also on the local network ([v2/serve.rs:575](../../../crates/peerdrop/src/v2/serve.rs#L575)) | Same. Its grant is deleted |
| Unpaired peer that holds a valid token | The token still admits it, and without a prompt if the token says so | Same. Show those tokens at unpairing |
| Token-free QR or link invitation | It only says where to connect. The rows above apply | Same |
| Holder of a one-time invitation (`--uses 1`) | One delivery into the token's folder. Asks only with `--ask` | Same. It never becomes a standing grant |
| Holder of a longer token | As the token says, until it ends | Same |
| One-use spoken code session (experiment, off) | The session's consent rules | Same. It never creates a grant |
| Token proof that fails | `token_invalid`, `token_expired` or `token_used_up`. No prompt, no fallback to pairing | Same |
| Retry of a delivery that was accepted before | Proof only: nobody is asked. More files: asked, or taken by the token | Same. A grant covers a retry only while the grant is still valid |

Pairing alone never writes a file: the
[live prompt tests](../../../interop/python/tests/test_v2_pair_consent.py) show this.

## The proposed grant

### Create

The person opens a separate **Always accept from this device** action for a device that is
already paired. The screen shows the label and fingerprint, the folder, the end, the routes and
every limit. Cancel leaves nothing. No offer, prompt, pairing, message from a peer or default
creates a grant. An "always accept" box on an offer prompt is out of scope for the first
version. Each person gets a grant of their own, never a group or "all paired devices".

| Field | Rule |
| --- | --- |
| Peer | The full `peer_id` of a paired peer, and the time that pairing began |
| Destination | One folder that exists, chosen by the receiver. The host notes its identity, not only its path |
| Routes | **Local network** (default), or **from anywhere** by an explicit choice |
| End | An end date, or **until I turn it off**. The person picks one of the two; neither is preselected |
| Content | Regular files of known size. No text action, execute bit, symlink, replacement, opening or running |

A host that cannot enforce one of these must not offer the action.

### Limits

A lifetime total runs out, and then "always" is over. So the required limits are per delivery
and per day, and they refill.

| Limit | Required? | Proposed start |
| --- | --- | --- |
| Files per delivery | Yes | 500 |
| Bytes per file | Yes | 10 GB |
| Deliveries in 24 hours | Yes | 20 |
| Bytes in 24 hours | Yes | 20 GB |
| Free space that must stay on the drive | Yes, one setting for all grants | 10 GB |
| Deliveries or bytes in all | No | None |

The numbers are a starting point for review, not a measurement. The person can change them when
they create the grant. The 24 hours roll, so there is no midnight at which a double day fits.

The grant counts as a token does (§8.4): reserve before `accept`, spend durably just before it,
charge a retry once. The daily window is new work, because token limits count for the token's
whole life. The host stores the daily counts apart from delivery records, which it may forget.
An offer that is over a limit is not cut to fit. It goes to the normal prompt.

### What makes up for no end date

- **The list.** Each grant shows its last use, how much it has received, and since when.
- **A notice** for each delivery that a grant accepted, with the device and the folder.
- **A reminder** every 90 days that names the active grants. A grant unused for that long is
  marked. The reminder ends nothing by itself, because that would break "until I turn it off".
- **Daily limits and the free-space floor**, which bound what one bad day can do.
- **One stop control** that suspends all grants at once, until a person turns them on again.

A host with no way to remind, such as a bare command line, shows the same in its list and says
so when `serve` starts.

### Routes: local network or from anywhere

| Choice | Where the sender may be |
| --- | --- |
| Local network (default) | The same network, as [§9.1](../peerdrop-v2.md#91-who-may-offer) defines it, checked when bytes move |
| From anywhere | Any path that both route policies allow ([§5](../peerdrop-v2.md#5-route-policy)), a relay too |

With the default, a friend in another home can still send, as any paired peer can, but
someone must answer the prompt. "From anywhere" removes that answer. Its risks, which the
screen must say in plain words:

- A lost, stolen or taken-over phone can put files on this computer from any place, also while
  nobody is near it.
- The receiver can be found and reached from outside. That needs a route policy with lookup,
  and `serve` running.
- A relay may carry the bytes. It cannot read them, but it sees sizes, times and addresses.
- Large files can arrive on a metered connection.

A grant never widens a route. With `serve --local`, a from-anywhere grant still takes only the
local network. Changing a grant from local to anywhere is a new grant.

### Change

A grant never changes. To change a limit, folder, peer, end or route, the person creates a new
grant and the old one ends. Re-pairing and reinstall never revive it (a restored state folder
is a [limit](#threats)). This matters because the library's `issue` call overwrites a token
record ([token.rs:251](../../../crates/peerdrop/src/token.rs#L251)), so an application can
widen a token in place today. The command has no such edit.

### Expire, revoke, unpair and stop

| Event | Token today | Proposed grant |
| --- | --- | --- |
| End date | Checked when the proof arrives. An accepted transfer may finish (§8.4) | Also checked at the decision. Stops new writes when it passes. A grant without one ends only by a person |
| Revoke | `token revoke` deletes the record ([token.rs:271](../../../crates/peerdrop/src/token.rs#L271)). Waiting and running work stops within about one second | Kept as revoked, not deleted. Stops the same work |
| Unpair | The token stays. The command lists it and offers `--revoke-tokens` | The grant is revoked |
| Stop one transfer | `cancel ID`. The permission stays | Same |
| Stop everything | Stop `serve`. Tokens work again at the next start | **Stop and revoke** on each grant, and one control that suspends all grants |

Unpairing ends a grant; revoking a grant leaves the pairing. Grants, tokens and pairing
records are three separate lists. The grant list shows the device, folder, routes, end, what is
left today, the last use and any transfer that runs now.

On revoke, unpair or expiry during a transfer, stop new writes, keep what was already saved,
and quarantine or delete unfinished items under the storage rules.

### Restart and revocation while offline

- **Restart.** Grants, revocations and spent counts are on disk before `accept` leaves. Reservations
  that were only waiting are released, as token reservations are now
  ([state.rs:240](../../../crates/peerdrop/src/state.rs#L240)). An unanswered prompt ends.
- **Revoke while `serve` is not running.** The change is local, so it takes effect at once and
  holds at the next start. The sender is not told. It finds out when it is asked or refused.
- **Revoke from another device.** There is no wire message for this. A device that asks for
  revocation of a grant on an unreachable receiver must show **pending**, never **stopped**.
  Remote and shared grants are out of scope.
- **Lost or restored state.** If the grant store or the clock cannot be trusted, accept
  nothing without a person. Never reset an end date or a counter. A clock that went back does not
  open a new 24 hours.

### Offers at the same time

Reserve a delivery, file count and bytes of the day in one step for all deliveries, before
acceptance. One offer wins the last allowance. The other gets `busy` while the first is reserved and, after it
is spent, goes to the normal prompt. For a token it gets `token_used_up`
([delivery.rs:825](../../../crates/peerdrop/src/delivery.rs#L825)). Two attempts at one
delivery never run at once (§9.4). Reservations are held in memory, so two processes on one
store could both take the last use. The command refuses a second `serve`
([serve.rs:269](../../../crates/peerdrop-cli/src/serve.rs#L269)); a grant host must have the
same rule or reserve on disk.

### Policy changes

| Change | Effect |
| --- | --- |
| Grant revoked, suspended or replaced | Applies to the next decision and stops running work |
| Route policy narrowed | Today it needs a restart of `serve`, which ends running sessions. A grant never widens a route |
| Network changes | Recheck the path before data and before the final commit. No public fallback |
| Inbox or `--inbox` setting changed | The grant keeps its own folder. It never moves to another one |
| Folder removed, replaced or turned into a link | Suspend the grant. The offer is handled as without it |
| New version of PeerDrop adds a feature or item kind | Existing grants do not cover it |

## Where an unattended agent stops

An open question is **consent required**: the `offered` event in
[the application interface](../../bindings/application.md#lifetime-and-order), or `asked` from
the command. The command marks `approve` and `decline` as needing `approval`
([serve.rs:623](../../../crates/peerdrop-cli/src/serve.rs#L623)), and its
[skill](../../../crates/peerdrop-cli/skill/SKILL.md) says to ask the user first.

An unattended agent must report the question and stop. It must not approve, pair, create a
token or grant, or widen one. If nobody answers, the sender gets `no_answer`, not a no. A
refusal ends once with `declined` and the real reason, such as `user_declined`, `no_answer`,
`unauthorized` or `token_used_up`. A prompt ID belongs only to that question.

**This is a rule, not a lock.** Any program that can run the command in the receiver's home
can also run `approve` or `token create`. A real lock needs the host to keep the agent away
from that home, or an approval surface that the agent cannot drive.

A future accept-by-grant needs its own event, so that an application can show that no person
was asked. Keep identities, folder names and authority out of telemetry.

## A LAN PIN, compared with a grant only

| | Reusable LAN PIN | One-use [spoken code](../peerdrop-v2.md#112-meeting-by-code-x-short-code-and-x-pake-pair) (exists, off) | Grant for a paired peer |
| --- | --- | --- | --- |
| Names the sender | No | Only for that meeting | Yes, by key |
| Bounds folder and size | Not by itself | One offer, the normal prompt | Yes |
| Can be guessed | Yes, needs attempt limits | Three guesses, stored | No secret |
| Take back from one person | No, all must get a new number | Not needed | Yes |
| Effort for the person | Type a number | Say a code each time | Pair once, grant once per person |

[LocalSend's PIN step](https://github.com/localsend/protocol/blob/62bd3406ec80d62f2ed46269cdc06c4dcc391083/README.md#L151-L157)
is easy to understand. A PIN flow would need its own review of entry, recovery, sharing,
revocation, accessibility and abuse. Never put a PIN in a URL, log, command line or grant
record.

## Threats

| Threat | Answer | What remains |
| --- | --- | --- |
| A copied link with an unattended token | Short expiry, `--first-peer`, use and byte limits, `token revoke` | The defaults set no use or byte limit |
| A stolen paired device or copied key | Local routes by default, daily limits, unpair | It cannot be told from the real one |
| A grant with no end date that was forgotten | List, last use, reminders, a notice per delivery, one stop for all | A person who ignores them keeps it open for good |
| A granted device fills the disk, day after day | Daily limits, and the free-space floor, below which a grant writes nothing | Up to the floor, over many days |
| A grant "from anywhere", and the phone is lost or taken over | Explicit choice, daily limits, notices, unpair | It writes from anywhere until the receiver learns of it |
| Someone picks "from anywhere" without knowing what it means | Local is the default, and the screen says the risks | The choice is the person's |
| A granted peer sends harmful or too many files | Narrow folder, limits, mark of a download (§9.2.1), no opening | The content is not checked |
| Two offers race for the last use | Atomic reservation | Two processes on one store (above) |
| Revoke at the same moment as an approval | A grant rechecks in the same step that spends | A token is watched once a second ([serve.rs:1171](../../../crates/peerdrop/src/serve.rs#L1171)), so `accept` can leave in that second |
| The store cannot be read during a transfer | A grant stops | A running token transfer goes on until a read succeeds (same code) |
| An old state folder is restored | The list shows what is active. Only an end date bounds it | A restore can bring back a revoked grant or token, for good if it has no end |
| The folder is swapped for a link | Check the folder's identity at each decision | The command opens a token's folder by its path each time ([serve.rs:425](../../../crates/peerdrop-cli/src/serve.rs#L425)) |
| An agent approves or grants by itself | The rule above | Not enforced |

## Open questions

1. Are the starting limits and the 90 days right? Review them before building.
2. Should an unattended token stop new writes at expiry, as a grant would, or keep §8.4?
3. Should a new token without `--uses` or `--max-total-bytes` warn?
4. Should the command record the token in `list --served`? Today it records no token
   ([serve.rs:193](../../../crates/peerdrop-cli/src/serve.rs#L193)).
5. How can a host show that an approval came from a person?

## Evidence and gate

```sh
uv run --frozen --project interop/python pytest -q -W error interop/python/tests/{test_v2_pair,test_v2_pair_consent,test_v2_grant_limits}.py
PEERDROP_CLI=/absolute/path/to/peerdrop uv run --frozen --project interop/python pytest -q interop/python/tests/test_app_contract.py -W error
```

The [live prompt tests](../../../interop/python/tests/test_v2_pair_consent.py) observe no file
or partial before approval, decline, timeout, an accepted offer, unpairing, a separate valid
token and its revocation across restarts. The
[pairing scenarios](../../../interop/python/tests/test_v2_pair.py) include a change during an
offer or a blocked read. The application checks exercise refusal and cancellation. They
establish the **current** boundary only. No test covers a standing grant, because none exists,
and none here covers a token across a change of network.

### What an existing push token can do

The [scoped token tests](../../../interop/python/tests/test_v2_grant_limits.py)
run two Python peers with a paired sender and a dedicated inbox. The receiver's application
asks in these tests. The first offer stays at its prompt while a second delivery arrives. Run
the same cases with one use remaining, then separately with a budget of five bytes.

| Step | Expected result under [§8.4](../peerdrop-v2.md#84-what-an-issuer-can-limit) |
| --- | --- |
| Grant names another peer, has expired or cannot cover the item | Respectively `token_invalid`, `token_expired` or `token_used_up`. No prompt or file. Pairing supplies no fallback. |
| First delivery awaits a decision | The other delivery sees `busy`. Only the first offer prompts. Neither writes bytes. |
| Decline the first offer | Release its reservation. A new delivery of the same size needs its own answer. |
| Approve one offer and restart | The same delivery can recover the saved result. No additional file or prompt. A new delivery sees `token_used_up`. |
| Reuse the delivery with a different digest at the same length or a valid grant for another folder | `delivery_conflict`. The single saved file remains in the original inbox. |
| Choose only the two-byte item from a five-byte offer, then restart | Three bytes remain. A four-byte offer is too large. The skipped three-byte item fits in a fresh delivery with a fresh prompt. A further byte is refused. |

### What must be ready first

1. **Version 2.0 is released.**
2. **Pairing has passed its [security review](../../extensions.md#promote-it)** ([#169](https://github.com/Today20092/peerdrop/issues/169)).
   A grant stands on pairing, which stays off by default until then
   ([§11](../peerdrop-v2.md#11-extensions-outside-v20)).
3. **The grant has its own security review**, and the result is recorded under
   [the extension rules](../../extensions.md). It is a new way to get access, and the pairing
   review does not cover it.
4. **The gaps above are closed for grants:** one check when revoking and accepting meet, stop
   on a store that cannot be read, the folder's identity, and one host per store.
5. **A sender that can do it:** an app on the phone that can pair and keeps one identity. The
   command does that for a send to a paired peer ID, and not for a send with a link.

Then it is off until a person turns it on, and belongs in the library's public API
([ADR 0001](../../adr/0001-public-transfer-api.md)). With it off, behavior does not change.
Tests cover: wrong peer and folder, revoked, ended, over each daily limit and the free-space
floor, unpaired and paired again, restart, a clock set back, a changed network, a local grant
met from outside, and conflicting offers. A grant needs a receiver that is running; it is not
offline delivery.

The [pairing review](../pairing-review-index.md) is separate.
