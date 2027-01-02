# Meeting by voice without a required operator

**Direction agreed for [#187](https://github.com/Today20092/peerdrop/issues/187), 2026-12-27.**
Anyone can contribute infrastructure. No single operator should be indispensable.
Version 2.0 is frozen, so build and test an **opt-in HTTPS volunteer ring** using **Rendezvous
Hashing (HRW)** over the signed CRDT volunteer directory ([§11.8](../peerdrop-v2.md#118-volunteer-relays-x-relay-list))
so two strangers on different networks can meet by voice — from native apps or browsers — with
no account, shared link, or project-operated server. A group may explicitly choose an
[optional self-hosted private directory](#optional-private-directory) instead.

This decision supersedes the earlier private-only draft and covers the design direction only.
There is no new default service, wire format, or permission. [Codes and pairing](../pairing-review-index.md)
stay off by default pending their [security review](https://github.com/Today20092/peerdrop/issues/169).

## How volunteers help

| Role | What it does | Who decides |
| --- | --- | --- |
| **Relay + NAT assist** (`#106`, `#108`) | Helps peers punch through NAT (QUIC address discovery) and forwards encrypted bytes when direct paths fail. | Volunteer opts in with rate/cap limits. Client picks locally by RTT bucket, Peak EWMA throughput, and hysteresis. |
| **Rendezvous ring** (`#187`) | Holds a short-lived contact hint (or bounded WebRTC signaling offer for `#166`) for a public locator, with a 2-party room cap. | Volunteer opts in separately (`--rendezvous`). Hosting a relay never enrolls rendezvous. Both peers converge via HRW. |
| **Authentication** (`§11.2`, `#169`) | Proves both devices know the 3 secret words via SPAKE2 PAKE. | Endpoints only. Neither directory nor relay ever sees the words, approves an offer, or grants folder access. |

Never send the secret words, a value that lets observers check them offline, a `pdt_` token, or
file metadata to any directory node. When a peer uses both rendezvous and a relay, the listener
prefers volunteers in **another network** than that relay, so that one server less often has both
jobs. That proves no other operator, and makes nobody anonymous
([§11.12](../peerdrop-v2.md#1112-meeting-by-code-across-networks-x-rendezvous)).

### Why an HTTPS volunteer ring instead of a BitTorrent / UDP DHT

See the full comparison and verified sources in [research-dht-rendezvous-2026-12-27.md](../../research-dht-rendezvous-2026-12-27.md):

- **Mainline DHT (`BEP 5` / `BEP 44`) does not fit:** `BEP 5` stores only 6-byte `IPv4:port`
  (no `peer_id`, no relay URL, no IPv6), and `BEP 44` requires knowing the publisher's public
  key in advance.
- **Browsers work out of the box:** §11.8 nodes already speak HTTPS + CORS (`server.rs`), while
  browsers cannot speak UDP DHT.
- **Fast convergence (< 300 ms vs. seconds/minutes):** clients already hold the compact
  (≤512 entries) CRDT-merged volunteer list (`relays.rs`), so lookup is a single parallel HTTPS
  round-trip instead of multi-hop DHT routing.
- **Less exposure to scrapers:** an HTTPS rendezvous node can enforce a 2-party **crowded-room**
  cap (like Magic Wormhole's mailbox) instead of exposing a listener's address to every DHT node.
  A scraper who asks before the real caller still gets the hint.
- **Shared signaling for `#166`:** the same opt-in HTTPS ring can carry bounded WebRTC SDP
  offers for direct browser transfers without introducing a second directory.

### A meeting when volunteers join, leave, or disagree

1. **Independent bootstrap:** both users explicitly select the public volunteer directory (or a
   named private group). Each device loads its own replaceable starting contacts (multi-operator
   `seed.json` + HTTPS mirrors, editable without a software update) and merges signed entries
   via §11.8 CRDT anti-entropy (`merge` / `difference`).
2. **Deterministic HRW placement (`W = 3`, `R = 5` sloppy quorum):**
   - The listener picks a random public locator of three numbers from 1 to 999, such as `417-829-361`.
     These 997,002,999 values cut the collision risk of 100 meetings at once from 9.44% to 0.00001%.
   - Using **Rendezvous Hashing (HRW)** over `BLAKE3("peerdrop/hrw/v1\0" || namespace || locator || time_bucket || node_key)`,
     the listener selects the top **`W = 3`** opt-in rendezvous nodes from **distinct IPv4 `/24`
     and IPv6 `/48` subnets** and registers an ephemeral contact hint in parallel.
   - For `x-short-code`, the listener binds a **throwaway per-meeting `peer_id`** so public
     directory nodes cannot correlate meetings of one device over time.
3. **Churn tolerance on lookup:**
   - Volunteer A goes offline, or Volunteer D joins on one peer's list before the other syncs.
   - Because HRW moves only `1/N` of keys on a membership change, the joiner queries its top
     **`R = 5`** distinct-subnet HRW nodes **in parallel** (checking adjacent 10-minute buckets
     near boundaries for clock skew).
   - [Measured](../../research-dht-rendezvous-2026-12-27.md#how-often-two-devices-meet),
     two devices whose lists are 75% alike met in 98.7% of tries with 100 volunteers. After one
     of the three nodes was lost they met in 93.9%, and after two in 73.6%. With equal lists
     they always met. These numbers replace the earlier claim of more than 99%.
   - Identical hints collapse to one candidate. Conflicting live hints stop the meeting
     fail-closed — never try the PAKE words against multiple candidates. So one bad node can
     stop a meeting: if 5% of volunteers are bad, 23% of meetings ask one.
   - Each node enforces a **2-party room cap** (refusing a 3rd caller as crowded) and drops
     hints immediately on release or 10-minute expiry.
4. **Endpoint verification & transfer:**
   - The two devices run §11.2 SPAKE2 directly (or over an allowed relay chosen independently
     for proximity and throughput under `#108`), check consent, and preserve one-use, original
     expiry, and durable 3-guess limits across replicas, routes, and restarts.
   - If zero valid replicas answer, report a bounded failure and offer a local meeting or link;
     never widen route policy or fall back silently to a default server.

Before any public trial, specify the exact §11.x JSON schema, HRW tie-break rules, ephemeral
`peer_id` binding for `x-short-code` vs. `x-pake-pair`, per-operator rate/storage/memory caps,
and run the [required server-offline test](#required-test-with-peerdrops-servers-offline).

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
| `x-relay-list` CRDT merge, `/24` & `/48` diversity caps, and CORS HTTPS server already exist, but `seed.json` is empty and IP URLs are rejected. | [relays.rs:197](../../../crates/peerdrop/src/v2/relays.rs#L197), [list.rs:35-86](../../../crates/peerdrop-cli/src/relay/list.rs#L35-L86), [seed.json](../../../crates/peerdrop-cli/src/relay/seed.json) |
| `local_only` allows no lookup. `private_only` allows private lookup only. | [route.rs:121-139](../../../crates/peerdrop/src/v2/route.rs#L121-L139), [§5.1](../peerdrop-v2.md#51-the-four-policies) |

## Policy for both options

Show the chosen directory and namespace separately from the code. A spoken code
cannot select an operator, supply a hostname or authorize any network contact.
Check policy before even asking for starting contacts. The volunteer ring
is public for this experiment, including when a device allows DHT lookup for known IDs.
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

## Optional private directory

A group can choose a self-hosted service and reserve short numbers centrally
within that group. Both users separately confirm an entry with the same HTTPS
address, group name and group access token. The service sees the listener's
hint and timing. Its outage affects the group. Never switch to or from this option
automatically. The following transcript, limits and risk estimates apply only
to this private alternative. They remain proposals.

### What goes to the service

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

### Synthetic transcript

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

### Proposed limits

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

### What the operator sees

Assume that the operator reads everything that reaches the service, and keeps it.

| Sees | Detail |
| --- | --- |
| Source IP and port | Of both devices, at each request. |
| Group, token, slot | Which members meet, and how busy the group is. |
| Contact hint | The listener's peer ID (ephemeral for public `x-short-code`; lasting only when the private group or pairing uses it) and its relay URLs, IP addresses and host names. |
| Timing | When a code was made, looked up and released, and how often a device comes back. A release shortly after a lookup suggests that the meeting worked. |
| Sizes and replies | Including failed and repeated lookups. |

The operator does not see the words, `w`, pairing messages, `pdt_` tokens, labels, file names,
contents or file metadata. Those stay on the connection between the two devices. If the operator
also runs the relay, they see the relay traffic too, though not the bytes in clear.

**Retention.** No raw request or access logs, on the service or in a proxy in front of it. Keep
rate buckets for a minute, drop hints at release and publish aggregate counts only. A client's
trace takes no hint, address, group name, service address or token: the
[trace allowlist](../../../crates/peerdrop-cli/src/trace.rs) lets out only numbers, flags and
fixed words. A promise about logs cannot be checked from outside.

### Guessing risk

Three words from 2,048 give `2048^3 = 2^33 = 8,589,934,592` codes. The slot is public and adds
nothing. Each exchange tests one code. This depends on the unreviewed cryptography of §11.2.

| Attacker | Guesses for one code | Chance for one code |
| --- | --- | --- |
| Anyone, against the listener | 3 | `3 / 2^33` = 3.5 × 10⁻¹⁰, 1 in 2.86 billion |
| A bad operator: against the listener, and against the sender with its own address as the hint | 3 + 3 = 6 | `6 / 2^33` = 7.0 × 10⁻¹⁰, 1 in 1.43 billion |

**Stopping a meeting is much easier than guessing.** Three connections use up a code. On the
public volunteer ring, each rendezvous node enforces a **2-party crowded-room cap** (refusing a
3rd caller), per-source rate limits and a large locator. These slow a blind scanner down, but the
limits count per node, not for the ring: [§11.12](../peerdrop-v2.md#1112-meeting-by-code-across-networks-x-rendezvous)
says how much of the locators a whole ring gives away, and how strangers can make a node `busy`.
The cap does not stop one who asks before the real caller: that one can burn all 3 guesses.

**Nobody tells the listener that its code was asked for.** No answer of a volunteer says so. The caller
hears `crowded` and asks the other person for a new code; the listener learns it from that person, or when
its code ends. A volunteer also cannot tell a stranger from the right caller after a restart, whose secret
is new. So a program says "this code was already asked for", and not that somebody else did it.

**A relay in a hint keeps its checked addresses for the meeting.** The caller checks that every
address is public. The Rust transport uses only those addresses, even on a retry or after a network
change, and checks the certificate against the relay's name. With a relay proxy the caller drops
the hint's relays. The Python peer checks the names but uses only direct paths. Neither peer uses
a service that finds devices by their keys. Once connected, peers can still suggest addresses for
UDP tests, including private addresses, before proving the words ([§11.12](../peerdrop-v2.md#1112-meeting-by-code-across-networks-x-rendezvous)).

On a private service, the group access token restricts lookups to group members.

A bad node can also refuse, delay, or return a wrong hint. A wrong hint cannot pass the words
without a right guess, and the exchange binds both peer IDs, so relaying messages between the
two devices fails.

### Compared with the Magic Wormhole mailbox server

Read at [protocols `566ee9e`](https://github.com/magic-wormhole/magic-wormhole-protocols/tree/566ee9e9a20f251256cf8b343ec3bbcb599efecd)
and [server `b0c1b82`](https://github.com/magic-wormhole/magic-wormhole-mailbox-server/tree/b0c1b822909416f0b8876f760ed7efb1ad952c9e).

| Subject | Magic Wormhole | PeerDrop HTTPS volunteer ring (+ optional private group) |
| --- | --- | --- |
| Operator | Default central mailbox server (replaceable by flag). | Volunteer ring via §11.8 signed CRDT list + HRW (`W=3 / R=5`); optional private group service. |
| Namespace | An [AppID](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/566ee9e9a20f251256cf8b343ec3bbcb599efecd/server-protocol.md#application-ids) that both sides use. | Explicit namespace / group selected locally before any network contact. |
| Slot | A [nameplate](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/566ee9e9a20f251256cf8b343ec3bbcb599efecd/server-protocol.md#nameplates) (1–999, then longer). | Public ring: three numbers of 1–999, such as `417-829-361`, + 10-min bucket. Private group: 1–999 allocated atomically. |
| Third device | The server [records it as crowded](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/566ee9e9a20f251256cf8b343ec3bbcb599efecd/server-protocol.md#mailboxes) and refuses it. | Adopted: each HTTPS rendezvous node enforces a 2-party crowded-room cap, plus endpoint 3-guess durability. |
| Data | Mailbox carries encrypted PAKE & transit messages. | Bounded contact hint only (or bounded WebRTC signaling hint for `#166`); PAKE runs endpoint-to-endpoint. |
| Expiry | Unused channels pruned after ~11 minutes. | At most 10 minutes, never extended; memory-only state. |
| Guessing | 16 bits by default and 1 guess: 1 in 65,536. | 33 bits and 3 guesses: 1 in 2.86 billion (~43,700× harder). |

## Required test with PeerDrop's servers offline

**Pending.** A local simulation cannot pass this test. Run it after design review
and implementation. Use generated files and disposable homes on separate networks.

1. Start with two fresh installs, no cached contacts, pairing, shared link, or private
   service. Give each a different set of independent volunteer starting contacts (e.g., 75%
   overlapping volunteer lists after sync). Keep all project-operated services and default
   provider lookup and relays offline from before first launch. Record attempted contacts as
   well as successful ones.
2. Use only a spoken code between the people. Remove one of the `W = 3` HRW rendezvous
   operators after registration and before lookup, and introduce a newly joined volunteer on
   only one side. Require a successful match via parallel `R = 5` lookup, ephemeral `peer_id`
   isolation, endpoint PAKE authentication, receiver approval, and verified delivery. Repeat
   Rust to Python and Python to Rust with fresh state. If the two devices' choices share no live
   volunteer, which [the measured placement](../../research-dht-rendezvous-2026-12-27.md#how-often-two-devices-meet)
   allows, record it and try again with a new code. Also remove one starting-contact
   provider before first launch.
3. Verify a third uninvited caller hitting the same slot gets a **crowded-room** refusal and
   cannot exhaust the listener's 3 endpoint guesses.
4. Fail the test on any dependency on a particular operator, attempted default fallback,
   or disclosure of secret words or file metadata to the directory. Record the revision,
   operator roles, aggregate contact counts, discovery and connection times, actual
   path, and delivery result. Keep personal identifiers and secrets out of evidence.
5. As a negative control, remove all reachable directory replicas. Require a bounded
   failure with no offer or fallback. Test relay loss separately.

### How long a loss takes

Tests in both peers lose every volunteer after they took the hint, and the relay of the hint apart
from them. Nobody else is asked, and no try of the code is spent before the devices reach each other.
The times are from one Windows computer on loopback, with a volunteer that takes the connection and
then says nothing. Two real networks were not tried.

| Lost | Who | Ends within | Measured | What the person reads |
| --- | --- | --- | --- | --- |
| Every volunteer | The caller | 10 s for the lookup. Without a hint there are no relay names to check | 4.1 s in Rust, 4.0 s in Python | "no volunteer knows this code" |
| Every volunteer | The listener that makes a code | 16 s for the relay lookup (2 s), registration (10 s) and release (4 s). This excludes making the code and waiting for the node to come online (up to 10 s in Rust). | Not measured | "too few volunteers" took the code or answered |
| Every volunteer | The listener that takes a code back | 4 s | 4.0 s in Rust | Nothing: the hint ends by itself after 10 minutes at most |
| The relay, before the call | A caller in Rust | The time that the app gives | 5.0 s of 5 s | "the other peer did not answer in time" |
| The relay, after the offer | The sender in Rust | About 35 s | 35 s | "connection lost: timed out". Nothing was saved |
| The relay, always | The caller in Python, which uses no relay | 5 s in the test | 0.4 s | `connection_lost` |

## Other checks before promotion

The specification, schema, fixtures, volunteer, and the clients in the Rust library and in Python
are built. The command has no client. Off by default, behind its own switch and
`--experimental-code`. No required project server. Its names start with `x-`
([extensions](../../extensions.md)).

| Test | Passes when |
| --- | --- |
| Rust sends to Python, and Python to Rust, on two networks, with no link shared | The file arrives, checked, after a person approved it |
| `local_only` on either side; public ring with `private_only` | The directory's own count shows zero requests from that side |
| Two private services, or two groups, that differ | No answer from the other one, and no second try elsewhere |
| Outage, cancel, expired code, crowded room, conflicting hints, node restart | The attempt ends cleanly with a reason. No fallback, no reuse |
| 1-of-3 replica drop + 25% membership list churn | Parallel `R = 5` HRW lookup ends in < 1 s, and meets as often as [measured](../../research-dht-rendezvous-2026-12-27.md#how-often-two-devices-meet) |
| Three wrong guesses, then a restart of the listener | No fourth guess |
| `direct_only` behind two NATs | It fails and says why. No file byte on a relay |
| A look at the node's memory, logs and both traces | No words, `pdt_` token, long-lived `peer_id` (public `x-short-code`), file name or metadata |

Before promotion: bundle this with [#169](https://github.com/Today20092/peerdrop/issues/169)
(codes/pairing) and `x-relay-list` into one [security review](../../extensions.md#promote-it)
and satisfy [the extension rules](../../extensions.md#promote-it).

## Where #187 stands

| Criterion | State |
| --- | --- |
| Opt-in HTTPS volunteer ring (HRW `W=3/R=5`, crowded room, ephemeral ID) + optional private group | **Direction agreed (2026-12-27), superseding the private-only comment.** [Placement measured](../../research-dht-rendezvous-2026-12-27.md#how-often-two-devices-meet) without a network. The internal [design review](https://github.com/Today20092/peerdrop/issues/187) of 2026-12-31 lets the build start. |
| Global relay proximity/throughput selection & volunteer onboarding (`#106`, `#108`) | Aligned in [research-dht-rendezvous-2026-12-27.md](../../research-dht-rendezvous-2026-12-27.md): QUIC NAT assist, LE IP certs, 50 ms buckets, Peak EWMA, dual-relay failover. |
| Policy before lookup, refusals, one use, expiry and attempt counts | Specified in [§11.12](../peerdrop-v2.md#1112-meeting-by-code-across-networks-x-rendezvous), and tested on one computer with the Python client and the volunteer of `peerdrop relay run --rendezvous`. |
| Experiment, schema and fixtures | Built for the public ring, with clients in the Rust library and in Python. A client in the command, and the private group, wait. |
| Fresh installs without project services on two networks, bundled security review | **Open.** No deployment or v2.0 wire change. |

## What was actually tested

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_rendezvous_cases.py
uv run --frozen --project interop/python pytest -q interop/python/tests/test_rendezvous_placement.py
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

The second command computes the [placement table](../../research-dht-rendezvous-2026-12-27.md#how-often-two-devices-meet) again. It uses hashes only.

The third command runs existing endpoint tests with generated inputs. On 2026-12-27
the first gave 39 passes, including a public outage and a collision with a private
alternative available. The third gave 3 passes. None of the three runs a real directory node.

[Relay hosting](https://github.com/Today20092/peerdrop/issues/106) and
[relay policy](https://github.com/Today20092/peerdrop/issues/108) confer no approval for a
meeting service.
