# Who may leave a file without another prompt?

**Design for [#181](https://github.com/Today20092/peerdrop/issues/181) · awaiting a maintainer decision.**
No permission, protocol or command change is approved here. Line numbers below are from
revision [64df092](https://github.com/Today20092/peerdrop/tree/64df092c).

## The decisions to make

| Question | Proposal | Why |
| --- | --- | --- |
| What is a standing grant for a paired device? | A record on the receiver, for one paired `peer_id` and one folder. It has no secret and is not on the wire. | The transport already proves the identity. A secret link is one more thing to leak. |
| Build it now? | No. Accept the design, then build it when somebody needs it, after an outside review. | A token already covers unattended receipt for programs and agents. |
| Keep `token create` unattended by default? | Yes. In a later change, show it: mark unattended tokens in `token list` and name the token in the record of what was received. | Creating the token is the opt-in. A new default would stop scripts that work today. |
| Add a LAN PIN? | No. | A reusable number does not say who sends, to where, or until when. |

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
| Paired peer with a grant that covers the offer | No such record | Accept without asking, inside the grant only |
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

The person opens a separate **Allow unattended receipt** action for a device that is already
paired. The screen shows the label and fingerprint, the folder, and every limit. Cancel leaves
nothing. No offer, prompt, pairing, message from a peer or default creates a grant. An
"always accept" box on an offer prompt is out of scope for the first version.

| Field | Rule |
| --- | --- |
| Peer | The full `peer_id` of a paired peer, and the time that pairing began |
| Destination | One folder that exists, chosen by the receiver. The host notes its identity, not only its path |
| Routes | Local network only, as [§9.1](../peerdrop-v2.md#91-who-may-offer) defines it, checked when bytes move |
| Expiry | Required. Propose 7 days, at most 30 |
| Limits | All required and positive: deliveries, files per delivery, bytes per file, total bytes |
| Content | Regular files of known size. No text action, execute bit, symlink, replacement, opening or running |

A host that cannot enforce one of these must not offer the action.

### Limit, use and change

The grant counts uses and bytes as a token does (§8.4): reserve before `accept`, spend durably
just before it, charge a retry once. An offer that is over a limit is not cut to fit. It goes
to the normal prompt.

A grant never changes. To change a limit, folder or peer, the person creates a new grant and
the old one ends. Nothing renews it, and re-pairing, restore or reinstall never revive it.
This matters because the library's `issue` call overwrites a token record
([token.rs:251](../../../crates/peerdrop/src/token.rs#L251)), so an application can widen a
token in place today. The command has no such edit.

### Expire, revoke, unpair and stop

| Event | Token today | Proposed grant |
| --- | --- | --- |
| Expiry | Checked when the proof arrives. An accepted transfer may finish (§8.4) | Also checked at the decision. Stops new writes when it passes |
| Revoke | `token revoke` deletes the record ([token.rs:271](../../../crates/peerdrop/src/token.rs#L271)). Waiting and running work stops within about one second | Kept as revoked, not deleted. Stops the same work |
| Unpair | The token stays. The command lists it and offers `--revoke-tokens` | The grant is revoked |
| Stop one transfer | `cancel ID`. The permission stays | Same |
| Stop everything | Stop `serve`. Tokens work again at the next start | One **Stop and revoke** control per grant, and one that suspends all grants until a person turns them on |

Unpairing ends a grant; revoking a grant leaves the pairing. Grants, tokens and pairing
records are three separate lists. The grant list shows the device, folder, what is left, the
end time, the last use and any transfer that runs now.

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
  nothing without a person. Never reset an expiry or a counter.

### Offers at the same time

Reserve a use, file count and bytes in one step for all deliveries, before acceptance. One
offer wins the last allowance. The other gets `busy` while the first is reserved and, after it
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
| Effort for the person | Type a number | Say a code each time | Pair once, grant once |

[LocalSend's PIN step](https://github.com/localsend/protocol/blob/62bd3406ec80d62f2ed46269cdc06c4dcc391083/README.md#L151-L157)
is easy to understand. A PIN flow would need its own review of entry, recovery, sharing,
revocation, accessibility and abuse. Never put a PIN in a URL, log, command line or grant
record.

## Threats

| Threat | Answer | What remains |
| --- | --- | --- |
| A copied link with an unattended token | Short expiry, `--first-peer`, use and byte limits, `token revoke` | The defaults set no use or byte limit |
| A stolen paired device or copied key | Local routes, short expiry, limits, unpair | It cannot be told from the real one |
| A granted peer sends harmful or too many files | Narrow folder, limits, mark of a download (§9.2.1), no opening | The content is not checked |
| Two offers race for the last use | Atomic reservation | Two processes on one store (above) |
| Revoke at the same moment as an approval | A grant rechecks in the same step that spends | A token is watched once a second ([serve.rs:1171](../../../crates/peerdrop/src/serve.rs#L1171)), so `accept` can leave in that second |
| The store cannot be read during a transfer | A grant stops | A running token transfer goes on until a read succeeds (same code) |
| An old state folder is restored | A required expiry bounds a grant | A restore can bring back a revoked token or grant until it expires |
| The folder is swapped for a link | Check the folder's identity at each decision | The command opens a token's folder by its path each time ([serve.rs:425](../../../crates/peerdrop-cli/src/serve.rs#L425)) |
| An agent approves or grants by itself | The rule above | Not enforced |

## Open questions

1. Is there a real user who needs a grant for a paired device, and not a token?
2. Should a grant allow direct paths beyond the local network later?
3. Should an unattended token stop new writes at expiry, as a grant would, or keep §8.4?
4. Should a new token without `--uses` or `--max-total-bytes` warn?
5. Should the command record the token in `list --served`? Today it records no token
   ([serve.rs:193](../../../crates/peerdrop-cli/src/serve.rs#L193)).
6. How can a host show that an approval came from a person?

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

### Before a grant is built

- A maintainer records the decision under [the extension rules](../../extensions.md).
- A reviewer from outside assesses it, because it is a new way to get access.
- It is off until a person turns it on, and belongs in the library's public API
  ([ADR 0001](../../adr/0001-public-transfer-api.md)). With it off, behavior does not change.
- Tests cover: wrong peer and folder, revoked, expired, exhausted, unpaired and paired again,
  restart, a changed network and conflicting offers.

The [pairing review](../pairing-review-index.md) is separate.
