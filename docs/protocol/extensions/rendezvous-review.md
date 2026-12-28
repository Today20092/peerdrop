# Should a service help two devices meet?

**Proposal for [#187](https://github.com/Today20092/peerdrop/issues/187). Nothing here is built
or approved. Defer a public service.** A small private service, which each owner selects, is the
only thing proposed for an experiment. This page defines no server API, schema or code format
yet. [Existing code and pairing experiments](../pairing-review-index.md) stay off until an
outside review ([#169](https://github.com/Today20092/peerdrop/issues/169)).

## What the owner has to decide

| # | Question | Recommended | Why |
| --- | --- | --- | --- |
| 1 | Try a meeting service at all? | Yes, as a private, self-hosted experiment. No public service and no default address. | Nobody then runs a service for strangers, or has to handle their abuse. |
| 2 | Must a client prove that it belongs to the group? | Yes, with one access token for each group. | Without it, anyone who reaches the service can [read every address in it](#who-can-ask-the-service). |
| 3 | Who picks the slot? | The service, at random, in the same step that stores the address. | Two devices cannot get the same slot. |
| 4 | What survives a service restart? | Nothing. It gives out no slot for the first 10 minutes. | No disk, no saved addresses and no clock to trust. |
| 5 | Can the operator see the device's long-lived peer ID? | Yes in the private experiment, and say so. Decide again before any public service. | A new key for each meeting would change how `serve` and pairing work. |

## What happens today

Checked in the code at revision `64df092c`. Line numbers move.

| Fact | Where |
| --- | --- |
| There is no meeting service. Without a link, a sender finds a code only on the local network. With a link, it uses the link. | [transfer.rs:210-213](../../../crates/peerdrop-cli/src/transfer.rs#L210-L213), [transfer.rs:398-404](../../../crates/peerdrop-cli/src/transfer.rs#L398-L404) |
| The listener shows the slot over mDNS. If two devices show it, the sender connects to neither. | [serve.rs:117](../../../crates/peerdrop-cli/src/serve.rs#L117), [nearby.rs:147-163](../../../crates/peerdrop/src/nearby.rs#L147-L163) |
| Slots are 1 to 999. The listener picks a free one at random, without the ones it holds or sees nearby. | [code.rs:18](../../../crates/peerdrop/src/v2/code.rs#L18), [code.rs:198-227](../../../crates/peerdrop/src/v2/code.rs#L198-L227) |
| A code has three guesses, counted and stored before the exchange. It works once. | [code.rs:20](../../../crates/peerdrop/src/v2/code.rs#L20), [code.rs:284-336](../../../crates/peerdrop/src/v2/code.rs#L284-L336) |
| The sender also stops after three tries with one code, and after one success. | [code.rs:341-362](../../../crates/peerdrop/src/v2/code.rs#L341-L362) |
| The command makes codes for 10 minutes. The library allows an hour at most. | [serve.rs:36](../../../crates/peerdrop-cli/src/serve.rs#L36), [code.rs:22](../../../crates/peerdrop/src/v2/code.rs#L22) |
| Spoken codes need `--experimental-code`. | [serve.rs:63-67](../../../crates/peerdrop-cli/src/serve.rs#L63-L67) |
| `serve` uses the device's stored key, so its peer ID stays the same between runs. | [serve.rs:222](../../../crates/peerdrop-cli/src/serve.rs#L222), [home.rs:258-259](../../../crates/peerdrop-cli/src/home.rs#L258-L259) |
| `local_only` allows no lookup. `private_only` allows private lookup only. | [route.rs:121-139](../../../crates/peerdrop/src/v2/route.rs#L121-L139), [§5.1](../peerdrop-v2.md#51-the-four-policies) |

## Agree on one place before any lookup

Both users would separately select the same preconfigured service and namespace (a group
name), such as their organization's file transfer group. One entry holds the `https` address of
the service, the group name and the group's access token. An administrator hands it over, or each
owner adds it and confirms it. It works like the `--relay` and `--lookup` lists of
`private_only` today ([network.rs:67-77](../../../crates/peerdrop-cli/src/network.rs#L67-L77)):
a service on the owner's own list is private, and every other one is public.

The listening device shows the code and, apart from it, the name of the entry. The sender selects
the entry of that name from its own list. There is no directory lookup, hostname made from a
code, automatic enrollment, relay-list import, redirect or search of other entries. The code
itself keeps its format and says nothing about the service, so nobody can send a client to a
service of their choice with a code.
Recheck [route policy](../peerdrop-v2.md#5-route-policy) on each device **before DNS,
registration or lookup**, again before dialing, at negotiation and on every path change.
The stricter combination wins. Treat a service as public unless that device's owner listed
it. Even a private entry needs permitted resolution and transport. No implicit redirects.

* `local_only` uses the existing local method and makes zero service contacts.
* `private_only` may use only the named, owner-approved private service. If the devices
  disagree, say no compatible service. Never try a public service or ordinary DNS.
* `direct_only` may obtain permitted contact hints. All file bytes still require a direct
  path. A meeting does not open a payload relay. Across two networks this often fails, because
  without a relay it cannot cross two NATs ([§5.1](../peerdrop-v2.md#51-the-four-policies)).
* The listening device applies its policy **before it registers**, as registering publishes an
  address. It sends only the hints that the policy allows. The sender drops forbidden hints
  before it resolves a name or dials, as for any link
  ([§10.1](../peerdrop-v2.md#101-links)).
* `auto` still requires an explicit choice. Public behavior in the [decision table](rendezvous-cases.md)
  is hypothetical. Outage, disagreement, cancellation, ambiguity and capacity limits all stop
  the operation. Offer a local meeting or a separately approved invitation when possible.

### When each side chooses a different policy

The offline model can see both policies and service lists. A real device can check only
the choices it already knows. Enforce the local policy before any contact. If a user
requires advance agreement, obtain it out of band or stop. A later handshake cannot
undo an earlier lookup. A service counts as private for both sides only if each owner
approved it. An address learned from the other device cannot supply that approval.

The [policy tests](../../../interop/python/tests/test_rendezvous_cases.py) cover
all 16 ordered pairs of current policies. For each pair they check three choices.

| Shared choice | Before contacting a service | Candidate after a successful meeting |
| --- | --- | --- |
| A local path, even if it appears second | No service contact | Direct LAN only |
| A mutually approved private service | Stop if either side requires `local_only` | Direct if either side requires `direct_only`. A private relay can otherwise be considered. |
| A public service | Stop if either side requires `local_only` or `private_only` | Direct if either side requires `direct_only`. A public relay can otherwise be considered. |

These are candidate permissions. The test counts calls on a fake mailbox. A real
client still has to enforce the actual route before any bytes move.

## What goes to the service

The listening device registers one **contact hint**. The sender registers nothing.

| Request | Sends | Gets |
| --- | --- | --- |
| Allocate | group, access token, contact hint | slot, release token, seconds it lasts |
| Look up | group, access token, slot | contact hint, or nothing |
| Release | group, slot, release token | done |

* The **contact hint** is a [§10.1 link](../peerdrop-v2.md#101-links) with `m=push` and no
  `#token`: a peer ID and relay, IP or host hints. It has at most 512 bytes. The service refuses
  a `#`. It grants nothing.
* **Payload** does not pass the service. It has no queue for messages.
* **Authorization** stays between the two devices: the three words, then the person who
  approves the offer. A slot, a hint and an access token give no right to send a file.
* **The release token** is random. Only the device that allocated a slot can remove its hint.
* There is no request that lists slots.

The client picks no slot. It asks the library for a code in the slot that it got, by giving
`open_code` every other slot as taken, as
[a test does now](../../../crates/peerdrop/src/v2/code.rs#L217). If the device still holds that
slot, it releases it and stops. The person can try again.

### Who can ask the service

With no access token, a stranger can look up all 999 slots. At the limits below, one source
address gets 6 requests a minute, or 60 in a 10-minute code. `999 / 60 = 16.65`, so 17 addresses
read one whole group within the life of its codes. That gives them every listed peer ID and
address, and they can then use up the three guesses of each code. They also use 999 of the 1,200
requests that the service admits in those 10 minutes. The access token stops this for outsiders.
It does not stop a member of the group, or the operator.

## Synthetic transcript

The short name and meeting place serve different purposes in the
[Magic Wormhole mailbox design](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/main/server-protocol.md#concepts).
For this proposal the service supplies a bounded contact hint only. Letters below are
placeholders. No line is a message to send on a network.

| Elapsed | Event | Observation |
| --- | --- | --- |
| 0 s | Both select private service A, group G, permitted by both policies | No contact yet |
| 1 s | Receiver allocates in G with its hint | One atomic step picks a free slot S, end at 601 s |
| 1 s | Another device allocates in G at the same time | It gets another free slot, never S |
| 2 s | A caller selected the same service but group H | No match to G. No scan of other groups. |
| 3 s | Sender looks up S in G | One candidate hint. Still no peer identity decision or file permission. |
| 4 s | Sender checks the permitted candidate | Endpoint rules govern the exchange. The operator receives no secret words. |
| 5 s | The meeting ends in use, cancellation or exhaustion | Receiver releases. Remove the hint at once. Keep only the occupied marker until 601 s. |
| 6 s | A delayed reply arrives | Discard. No contact, offer, reuse or refresh. |
| 7 s | Service restarts | Hints and markers are gone. Lookups find nothing. No allocation for 600 s. |
| 600 s | Without that restart, an allocation looks for a slot | S is still occupied. No early reuse. |
| 601 s | Original deadline arrives | Expire and purge the marker. An old client operation remains terminal. |

An honest service holds one hint for a slot. Do not pick between two candidates for one slot,
from a faulty service or from a service and the local network. Stop, discard both answers and
request a fresh meeting from the users. A lookup cannot extend an expiry. If a client notices a
namespace mismatch or expired deadline before contact, it stops locally. Expiry learned from
the selected service stops the attempt just as firmly.

## Proposed limits

Use these limits for planning. No service capacity or public defaults have been established.

| Resource | Trial ceiling and action at the limit |
| --- | --- |
| Namespaces and slots | At most four preconfigured groups per instance. Each has slots 1–999. At 999 active or held entries, return busy and issue no code. |
| Per slot | One contact hint of at most 512 bytes, and 128 bytes of bookkeeping (end time, hash of the release token, occupied state). No message queue. Refuse excess before retaining data. |
| Stored service data | 4 × 999 × 640 = 2,557,440 bytes of logical slot data, in memory. Indexes and connection overhead need a separate measured process limit. |
| Lifetime | The earlier of the code's end and ten minutes from allocation. No extension. The service sends seconds, not a date, so the clocks need not agree. |
| Restart | Keep nothing. Refuse allocation for 600 s after the start, measured with a monotonic clock. Every slot from before has then ended. |
| Traffic | At most 4 KiB per request or response, 64 requests in flight, 120 requests a minute globally and 6 per minute per source bucket. Bound buckets to 256. Refuse new work on overflow. Test shared-network fairness before rollout. |
| Waiting | One outstanding request per endpoint, 5 s maximum each, at most three service requests per side per meeting. No automatic retry after cancellation or a terminal answer. |

**Capacity check.** Under a rolling limit of 120 admitted requests per minute,
at most 1,200 new ten-minute reservations can coexist in steady operation, even
if every request allocates a slot. The four groups have 3,996 slots in total.
One group can still fill up. It is not a throughput estimate. A meeting takes
three requests: allocate, look up and release. Two meetings can fill one source
bucket for a minute. Test a shared office connection before choosing limits.

**Endpoint authority.** Service rate limits do not replace
[§11.2](../peerdrop-v2.md#112-meeting-by-code-x-short-code-and-x-pake-pair).
The existing endpoint counts attempts durably before proceeding, across all peers and
restarts. An interrupted exchange spends its attempt. Preserve the three-attempt cap,
one use even if the file transfer fails, expiry checks and refusal when state cannot be
stored. Neither a service restart nor another namespace resets those decisions. Pairing
still prompts. A [receive grant](receive-grants.md) would be a separate decision.

## What the operator sees

Assume that the operator reads everything that reaches the service, and keeps it.

| Sees | Detail |
| --- | --- |
| Source IP and port | Of both devices, at each request. |
| Group, token, slot | Which members meet, and how busy the group is. |
| Contact hint | The listener's peer ID, which stays the same between runs, and its relay URLs, IP addresses and host names. These can include addresses of the home or office network. |
| Timing | When a code was made, looked up and released, and how often a device comes back. A release shortly after a lookup suggests that the meeting worked. |
| Sizes and replies | Including failed and repeated lookups. |

The peer ID links the meetings of one device over months and between groups. The operator does
not see the words, `w`, pairing messages, `pdt_` tokens, labels, file names, contents or file
metadata. Those stay on the connection between the two devices. If the operator also runs the
relay, they see the relay traffic too, though not the bytes in clear.

**Retention.** No raw request or access logs, on the service or in a proxy in front of it. Keep
rate buckets for a minute, drop hints at release and publish aggregate counts only. A client's
trace takes no hint, address, group name, service address or token: the
[trace allowlist](../../../crates/peerdrop-cli/src/trace.rs) lets out only numbers, flags and
fixed words. A promise about logs cannot be checked from outside. The private service is for
people who trust its operator with the table above.

## Guessing risk

Three words from 2,048 give `2048^3 = 2^33 = 8,589,934,592` codes. The slot is public and adds
nothing. Each exchange tests one code. This depends on the unreviewed cryptography of §11.2.

| Attacker | Guesses for one code | Chance for one code |
| --- | --- | --- |
| Anyone, against the listener | 3 | `3 / 2^33` = 3.5 × 10⁻¹⁰, 1 in 2.86 billion |
| A bad operator: against the listener, and against the sender with its own address as the hint | 3 + 3 = 6 | `6 / 2^33` = 7.0 × 10⁻¹⁰, 1 in 1.43 billion |

Over a whole service: 120 requests a minute are `172,800` a day. A meeting needs at least an
allocation and a lookup, so at most `86,400` meetings a day. An attacker who attacks every one
of them gets `86,400 × 3 = 259,200` guesses a day, and `259,200 / 2^33` = 0.003 % a day, or
about 1.1 % that one code anywhere falls in a year of attacks at full load. A bad operator
doubles that.

What a right guess gives: as the sender, one offer that a person still has to approve. As a
false listener, the file that the sender meant for somebody else.

**Stopping a meeting is much easier than guessing.** Three connections use up a code. Today only
someone who can reach the listener can do that
([§11.2](../peerdrop-v2.md#112-meeting-by-code-x-short-code-and-x-pake-pair)). With a service,
whoever can look up the slot can reach it from the internet. The access token limits this to the
group. The service's rate limits do not count the guesses, because guesses go straight to the
listener.

A bad service can also refuse, delay or give a wrong hint. A wrong hint cannot pass the words
without a right guess, and the exchange binds both peer IDs, so passing messages on between the
two devices fails.

## Compared with the Magic Wormhole mailbox server

Read at [protocols `566ee9e`](https://github.com/magic-wormhole/magic-wormhole-protocols/tree/566ee9e9a20f251256cf8b343ec3bbcb599efecd)
and [server `b0c1b82`](https://github.com/magic-wormhole/magic-wormhole-mailbox-server/tree/b0c1b822909416f0b8876f760ed7efb1ad952c9e).

| Subject | Magic Wormhole | This proposal |
| --- | --- | --- |
| Namespace | An [AppID](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/566ee9e9a20f251256cf8b343ec3bbcb599efecd/server-protocol.md#application-ids) that both sides must use. Applications agree on the server in advance. | A group on a service that each owner selected. |
| Slot | A [nameplate](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/566ee9e9a20f251256cf8b343ec3bbcb599efecd/server-protocol.md#nameplates). The server [picks a random free one](https://github.com/magic-wormhole/magic-wormhole-mailbox-server/blob/b0c1b822909416f0b8876f760ed7efb1ad952c9e/src/wormhole_mailbox_server/server.py#L227), 1–999 first, then longer numbers. | The service picks from 1–999 only, then says busy. |
| Third device | The server [records it as crowded](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/566ee9e9a20f251256cf8b343ec3bbcb599efecd/server-protocol.md#mailboxes) and refuses it. | Any group member can look a slot up. The listener counts guesses. |
| Data | A mailbox that [carries the clients' messages](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/566ee9e9a20f251256cf8b343ec3bbcb599efecd/security.md#metadata-leaks), so the server sees their sizes and times. | One contact hint. The devices then talk to each other. |
| Expiry | Unused channels are [pruned after 11 minutes, checked every 5](https://github.com/magic-wormhole/magic-wormhole-mailbox-server/blob/b0c1b822909416f0b8876f760ed7efb1ad952c9e/src/wormhole_mailbox_server/server_tap.py#L66-L68). | At most 10 minutes, never extended. |
| Restart | A [database keeps the messages](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/566ee9e9a20f251256cf8b343ec3bbcb599efecd/server-protocol.md#persistence). | Keeps nothing, then waits 10 minutes. |
| Access and abuse | Open to all. It can ask for [hashcash](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/566ee9e9a20f251256cf8b343ec3bbcb599efecd/server-protocol.md#permission-to-use-the-server). It can list nameplates unless the operator [turns that off](https://github.com/magic-wormhole/magic-wormhole-mailbox-server/blob/b0c1b822909416f0b8876f760ed7efb1ad952c9e/src/wormhole_mailbox_server/server_tap.py#L34). I found no rate limit in the files that I read. | A group token, rate limits and no list. |
| Addresses | [Any server involved learns both IP addresses](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/566ee9e9a20f251256cf8b343ec3bbcb599efecd/security.md#ip-address-leakage-and-anonymity). | The same, plus the peer ID and address hints. |
| Guessing | 16 bits by default and [one guess: 1 in 65,536](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/566ee9e9a20f251256cf8b343ec3bbcb599efecd/security.md#code-interception-attacks). | 33 bits and three guesses: 1 in 2.86 billion, about 43,700 times less likely. |

## The experiment, only after approval

Not built. It needs, in one change: a section of the specification, a schema, generated
fixtures that a service and a client must accept or refuse, a service, and two clients, one in
Rust and one in Python written from the text alone. Off by default, behind its own switch and
`--experimental-code`. No default service address. Its names start with `x-`
([extensions](../../extensions.md)).

| Test | Passes when |
| --- | --- |
| Rust sends to Python, and Python to Rust, on two networks, with no link shared | The file arrives, checked, after a person approved it |
| `local_only` on either side. A public service with `private_only` | The service's own count shows no request from that side |
| Two private services, or two groups, that differ | No answer from the other one, and no second try elsewhere |
| Outage, cancel, expired code, full group, service restart | The attempt ends with a reason. No fallback, no reuse |
| Three wrong guesses, then a restart of the listener | No fourth guess |
| `direct_only` behind two NATs | It fails and says why. No file byte on a relay |
| A look at the service's memory, logs and both traces | No words, `pdt_` token, file name or metadata |

Before any promotion: a public outside review, with [#169](https://github.com/Today20092/peerdrop/issues/169)
for the codes, and the other [extension rules](../../extensions.md#promote-it). A review of the
codes does not approve this service.

## Where #187 stands

| Criterion | State |
| --- | --- |
| Same service and namespace, 999 slots, simultaneous allocations, collisions, expiry, capacity, restarts, private discovery | Covered on paper. No capacity is measured |
| Hints apart from payload and authorization, what operators see, no words or file metadata, bounds on storage, requests, retention and abuse | Covered on paper. A member or a bad operator can still stop meetings |
| Policy before lookup, refusals, one use, expiry and attempt counts | Covered by the design, the offline table and the endpoint tests. No real service or client |
| Experiment, schema, fixtures, Rust and Python across networks, outside review | **Open.** Waits for the owner's decision |

## What was actually tested

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_rendezvous_cases.py
uv run --frozen --project interop/python pytest -q interop/python/tests/test_v2_code.py -k 'lockout_and_restarts or kept_session_send_once or works_once_for_one_of_two'
```

The first command exercises the offline table and records calls to a fake
mailbox. A separate [reservation test](../../../interop/python/tests/test_rendezvous_cases.py)
uses two connections to a disposable SQLite file. Only a group, slot and end
time go to disk. One connection holds a write transaction while the other
requests the same slot. The second writer first encounters a busy database,
then an occupied slot after the first commit. Neither result grants a slot.

Reopening the file checks a short endpoint deadline and the full 600-second
ceiling independently, with the same slot in different groups. A synthetic
batch fills one group and checks that every slot stays occupied before expiry.
This tests a possible single-host primitive without sleeping, issuing codes or
selecting a production database. It does not measure throughput, random
selection, network failures, clock recovery or a crash during a write.

The second command runs existing endpoint tests with generated inputs. On 2026-12-27, at
revision `64df092c`, the first gave 37 passed and the second 3 passed. Neither runs a real
service. The offline reservation test shows one way to reserve a slot with a database. The
proposal above keeps slots in memory instead, so it needs no database.

[Relay hosting](https://github.com/Today20092/peerdrop/issues/106) and
[relay policy](https://github.com/Today20092/peerdrop/issues/108) confer no approval for a
meeting service.
