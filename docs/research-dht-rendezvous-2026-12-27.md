# Global volunteer infrastructure: HTTPS rendezvous ring, proximity and churn

2026-12-27 · Research for [#187](https://github.com/Today20092/peerdrop/issues/187), [#106](https://github.com/Today20092/peerdrop/issues/106), [#108](https://github.com/Today20092/peerdrop/issues/108) and [#166](https://github.com/Today20092/peerdrop/issues/166). No change to version 2.

**Use an opt-in HTTPS volunteer ring with Rendezvous Hashing (HRW) instead of a UDP DHT.**
Two strangers on a voice call, on different networks and with no link or account, should be
able to meet even if PeerDrop stops running every server. Anyone should be able to contribute
infrastructure, and no single operator should be indispensable.

Reusing the signed, self-merging directory already specified in [§11.8](protocol/peerdrop-v2.md#118-volunteer-relays-x-relay-list)
and implemented in [relays.rs](../crates/peerdrop/src/v2/relays.rs) gives PeerDrop one
decentralized volunteer pool that serves three opt-in jobs over ordinary HTTPS:

1. **Encrypted relaying + NAT assist (`#106`, `#108`)** — chosen locally for **speed and proximity**.
2. **Spoken-code rendezvous (`#187`)** — chosen deterministically by **Rendezvous Hashing (HRW)** for **agreement under churn**.
3. **Direct browser WebRTC signaling (`#166`)** — reuses the same HTTPS ring to swap bounded signaling offers with zero central server.

A volunteer opts into each role separately. Running a relay never enrolls a host in rendezvous.
A group that wants a private operator can still choose the [optional self-hosted directory](protocol/extensions/rendezvous-review.md#optional-private-directory).

## Why a BitTorrent / UDP DHT is the wrong fit for spoken codes

PeerDrop already depends on the Mainline BitTorrent DHT for optional known-ID lookup, so a DHT
looks tempting at first glance. Checking the primary specifications reveals four hard mismatches:

1. **[BEP 5](https://www.bittorrent.org/beps/bep_0005.html) cannot carry a PeerDrop hint.**
   `announce_peer` / `get_peers` stores only 6-byte `IPv4:port` pairs — unsigned, no IPv6, no
   `peer_id`, and no relay URL. Two devices behind NAT cannot connect from an `IPv4:port` alone.
2. **[BEP 44](https://www.bittorrent.org/beps/bep_0044.html) has a chicken-and-egg key problem.**
   Mutable items are addressed by `SHA1(ed25519_pubkey || salt)`. A caller must already know the
   publisher's public key before looking up the record. Two strangers speaking a code do not.
   Deriving that key from the public slot lets anyone overwrite the slot; deriving it from the
   three secret words exposes those 33 bits to offline guessing by anyone who scrapes the DHT.
3. **3-guess denial of service.** In [code.rs](../crates/peerdrop/src/v2/code.rs#L20), a spoken
   code allows **3 total PAKE guesses** across all peers before locking out permanently. On a
   public DHT, any node observing `PUT` traffic sees the listener's address and can burn all 3
   guesses in milliseconds.
4. **Slow cold lookup and no browser support.** Public UDP DHTs take seconds to minutes on cold
   starts (Peer Copy's [archived IPFS DHT client](https://github.com/dennis-tra/pcp) reported
   2–3 minute waits), and browser pages cannot send raw UDP DHT packets without an HTTP gateway.

## Two different selection problems for global volunteers

When volunteers run all over the world — joining, dropping offline, or throttling bandwidth —
**relay choice** and **rendezvous choice** solve opposite problems and must use different rules:

| Job | Goal | How both peers choose | Handles global volunteers & churn by… |
| --- | --- | --- | --- |
| **Relay (`#108`)** | **Fastest & closest** path for bulk bytes | Each device probes locally and picks its own best home relay (shared in `r=` links) | Active RTT probes, **50 ms latency bucketing**, **Peak EWMA** throughput/error scoring, **hysteresis** (switch only if ≥33% faster), and **2 relays per link** for fast failover |
| **Rendezvous (`#187`)** | **Agreement** between two strangers who have not talked yet | Both devices run **Rendezvous Hashing (HRW)** over the opt-in HTTPS directory for `(namespace, locator, time_bucket)` | **Top `K_write = 3` distinct-subnet nodes** on register; **top `K_read = 5` in parallel** on lookup (**sloppy quorum**), finishing at the fastest responding node (~50–300 ms) |

**Why proximity selection cannot be used for voice rendezvous:** if Alice is in Florida and Bob
is in Germany, picking their nearest volunteer sends them to two different nodes and they never
meet. HRW guarantees they converge on the same small set of nodes, while querying those nodes
in parallel keeps wait time close to the fastest reachable replica. Once they exchange contact
hints and complete PAKE, each device still uses its own locally fastest direct path or relay
for file bytes.

## How global volunteer selection and churn work end to end

### 1. Membership without a central server (CRDT anti-entropy + reach checks)

PeerDrop's [§11.8](protocol/peerdrop-v2.md#118-volunteer-relays-x-relay-list) already builds a
decentralized membership layer similar in spirit to [SWIM](https://www.cs.cornell.edu/projects/Quicksilver/public_pdfs/SWIM.pdf)
gossip and [Dynamo](https://www.allthingsdistributed.com/files/amazon-dynamo-sosp2007.pdf)
anti-entropy:

- **Joining:** a new volunteer passes an outside reach check (public IP, valid web-CA TLS
  certificate, `/ping` or role health check) and posts its Ed25519-signed entry (valid up to
  6 hours, refreshed hourly) to any existing node. That node verifies reachability before
  accepting and gossiping it via `POST /.well-known/peerdrop/relays` (`difference()` sync).
- **Leaving or crashing:** no explicit deregistration is required. A silent node fails immediate
  parallel probes (bounded by a short deadline, ~3 s total in [relay-candidates.md](benchmarks/relay-candidates.md))
  and drops out of every peer's merged list automatically when its 6-hour entry expires.
- **Sybil & operator diversity:** [list.rs](../crates/peerdrop-cli/src/relay/list.rs#L35-L86)
  already caps entries per IPv4 `/24` and IPv6 `/48`. HRW selection enforces at most **one**
  chosen replica per `/24` or `/48` (and distinct operator keys) so one volunteer running ten
  nodes on one subnet never holds all replicas of a meeting.
- **Zero-domain volunteers (`#106`):** today [relays.rs](../crates/peerdrop/src/v2/relays.rs#L120-L126)
  rejects IP-literal URLs, blocking home volunteers who do not own a domain. Since
  [Let's Encrypt IP-address certificates](https://letsencrypt.org/2026/01/15/6day-and-ip-general-availability)
  reached general availability on 15 January 2026 (`shortlived` 6-day profile), allowing
  CA-verified IPv4/IPv6 URLs (alongside domain names) lets home hosts join with zero DNS setup
  while still working in browsers.
- **Bootstrap resilience (`#108`):** replace the empty [seed.json](../crates/peerdrop-cli/src/relay/seed.json)
  with 3–5 independent volunteer operators plus static HTTPS mirror URLs, and let users supply
  or replace seeds without upgrading the binary.

### 2. Picking the fastest, closest relay (`#108`)

1. **Bounded sample:** pick up to 12 candidates from the merged list (mixing previously fast
   relays with random entries, max 2 per `/24` or `/48`) so startup stays under ~3.5 s even
   with 512 listed volunteers ([relay-candidates.md](benchmarks/relay-candidates.md)).
2. **Latency bucketing (from [Syncthing](https://github.com/syncthing/syncthing/blob/main/lib/relay/client/dynamic.go)):**
   measure HTTPS/QUIC RTT to the sample, group relays into **50 ms buckets**, and randomize
   inside the lowest bucket so everyone in one city does not pile onto a single home PC.
3. **Peak EWMA throughput & error scoring (from [Finagle](https://twitter.github.io/finagle/guide/Clients.html) and [Linkerd](https://linkerd.io/2.16/features/load-balancing/)):**
   RTT alone does not predict file speed (a nearby relay on a 2 Mbps home uplink beats a 40 ms
   server on ping and then crawls). Track an exponentially weighted moving average of observed
   bytes/second and failures locally; demote slow or failing relays for a cool-down window and
   compare two candidates (**Power of Two Choices**, [Envoy](https://www.envoyproxy.io/docs/envoy/latest/intro/arch_overview/upstream/load_balancing/load_balancers))
   rather than trusting self-reported limits.
4. **Hysteresis + fast failover (from [iroh `net_report.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh/src/net_report.rs) and [RFC 8305](https://www.rfc-editor.org/rfc/rfc8305.html)):**
   keep the active home relay unless another is ≥33% faster to avoid flapping. Advertise **two**
   relays in `r=` invitations and keep one warm backup so a volunteer shutting down mid-transfer
   fails over in ~5–8 s instead of the ~50–60 s wait measured today.
5. **NAT assist first (`#106`):** enable QUIC address discovery on `peerdrop relay` so volunteer
   relays help ~90% of native peers punch through NAT and go direct ([Tailscale DERP](https://github.com/tailscale/tailscale/blob/main/derp/README.md)
   model), keeping volunteer bandwidth for the ~10% that truly need relayed bytes and browsers.

**Implementation constraint for #106 (2026-12-28).** `peerdrop relay run` still listens on TCP only.
In `iroh-relay` 1.7.0, `server::QuicConfig` takes a bind address and TLS configuration.
`QuicServer::spawn` opens its own UDP socket in `src/quic.rs`. That socket bypasses
[the TCP listener](../crates/peerdrop/src/relay_server/front.rs) that enforces the total rate,
period cap and connection limits. The [router mapping](../crates/peerdrop-cli/src/relay/mod.rs)
also requests TCP only. A successful TCP mapping says nothing about UDP 7842.
Before enabling discovery by default, enforce those limits on UDP too and report UDP binding
and reachability separately. The loopback test `quic_discovery_binds_with_relay_tls_on_loopback`
checks listener startup with the relay's file TLS configuration. It does not measure NAT traversal.

### 3. Converging on spoken codes under churn (`#187`)

1. **Rendezvous Hashing (HRW)** ([Thaler & Ravishankar 1998](https://doi.org/10.1109/90.663936)):
   for every opt-in rendezvous node `v` in the local merged list, compute
   `score(v) = BLAKE3("peerdrop/hrw/v1\0" || namespace || locator || time_bucket || v.key)`.
   Sort descending and pick top nodes from distinct `/24` / `/48` subnets.
   - **Churn property:** when 1 volunteer joins or drops out of `N`, only `1/N` of active codes
     change rank; all other meetings stay untouched.
2. **Asymmetric sloppy quorum (`W = 3`, `R = 5`):**
   - The **listener** registers its ephemeral contact hint in parallel on its top **`W = 3`**
     distinct-subnet nodes (succeeding as soon as ≥2 confirm, or ≥1 if the pool is tiny).
   - The **joiner** queries its top **`R = 5`** distinct-subnet nodes **in parallel** (checking
     both `current_bucket` and `previous_bucket` near a 10-minute boundary to tolerate clock skew).
   - The two devices then meet as often as the [measured placement](#how-often-two-devices-meet)
     says. These numbers replace the earlier claim of more than 99%.
   - **Ambiguity rule:** identical hints across replicas collapse to one match; two conflicting
     live hints for the same locator stop the meeting fail-closed.
3. **2-party crowded room & ephemeral `peer_id`:**
   - Borrowing [Magic Wormhole's mailbox](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/main/server-protocol.md#mailboxes),
     each HTTPS rendezvous node tracks slot occupancy and refuses a **third** caller as crowded,
     so later scrapers don't learn the hint. It does **not** stop a scraper who comes first: that
     one gets the hint, can use up the listener's 3 PAKE guesses, and the real caller is refused.
     The odds depend on the size of the ring: see the locator size below.
   - For `x-short-code`, the listener binds a **throwaway per-meeting `peer_id`** so public
     directory nodes never see a long-lived device identifier. Only `x-pake-pair` binds a lasting
     identity, after the PAKE check succeeds.
4. **Public locator size:** with uncoordinated global meetings, 1–999 slots have a **9.44%**
   collision chance at 100 simultaneous meetings (`1 - (1 - 1/999)^99`). Three numbers of 1–999, as
   in `417-829-361-abandon-zebra-useful`, give 997,002,999 locators and drop that to **0.00001%**
   while keeping the 3 PAKE words strictly off the wire. The last number stays the slot of
   [§11.2](protocol/peerdrop-v2.md#112-meeting-by-code-x-short-code-and-x-pake-pair).
   If a node answers 120 lookups a minute, scrapers can ask it 1,200 times in the ten minutes of
   a code: every one of 999 slots. Nodes share no limit, and anyone can compute which node holds a
   locator, so the whole ring gives away more. Two numbers were too few for that, so there are
   three: [§11.12](protocol/peerdrop-v2.md#1112-meeting-by-code-across-networks-x-rendezvous) says
   what remains.

#### How often two devices meet

Measured on 2026-12-31 with the hash above, `W = 3` and `R = 5`, over 10,000 meetings for each
row. "Lists alike" is the share of volunteers that both devices know. "Lost" are volunteers of the
three that go away after the listener registered. Shares are rounded to whole volunteers: 90% of 8 is 7.

| Volunteers on each list | Lists alike | None lost | One lost | Two lost |
| --- | --- | --- | --- | --- |
| 8 | 100% | 100.0% | 100.0% | 100.0% |
| 8 | 90% | 100.0% | 100.0% | 87.0% |
| 8 | 75% | 100.0% | 96.2% | 74.6% |
| 20 | 100% | 100.0% | 100.0% | 100.0% |
| 20 | 90% | 100.0% | 99.4% | 90.2% |
| 20 | 75% | 98.9% | 94.5% | 74.8% |
| 100 | 100% | 100.0% | 100.0% | 100.0% |
| 100 | 90% | 99.9% | 99.1% | 89.7% |
| 100 | 75% | 98.7% | 93.9% | 73.6% |

[The test](../interop/python/tests/test_rendezvous_placement.py) computes this table again on every
run. It takes each volunteer to be in a network of its own, to answer in time and to be honest. It
opens no connection, so it says nothing about speed or about DNS answers that differ between the devices.

**Known limit, accepted for the experiment on 2027-01-01 (#187).** With lists that differ by a quarter,
94 to 96% of meetings work after one volunteer was lost, and 74 to 75% after two. In the others the
caller finds nobody, and nothing is sent. Its person reads "no volunteer knows this code; check it, or
make a new one", and both people start again with a new code. This is enough while the experiment is off
by default. An AI coordinator decided this, not the owner, and the outside review (#169) can open it again.

**Keeping the relay in another network costs little.** A listener registers at volunteers in other
networks than the relay of its hint first
([§11.12](protocol/peerdrop-v2.md#1112-meeting-by-code-across-networks-x-rendezvous)). Here the relay is any
volunteer of the list, and the lists differ by a quarter:

| Volunteers, with the relay among them | Rule | The relay holds the hint too | All there | One lost | Two lost |
| --- | --- | --- | --- | --- | --- |
| 3 | no | 100.0% | 100.0% | 100.0% | 66.8% |
| 3 | yes | 100.0% | 100.0% | 100.0% | 67.4% |
| 4 | no | 74.1% | 100.0% | 100.0% | 74.8% |
| 4 | yes | 0.0% | 100.0% | 100.0% | 74.6% |
| 8 | no | 37.7% | 100.0% | 96.6% | 75.0% |
| 8 | yes | 0.0% | 100.0% | 96.4% | 74.2% |
| 20 | no | 15.4% | 99.1% | 94.8% | 74.7% |
| 20 | yes | 0.0% | 99.1% | 94.6% | 74.3% |
| 100 | no | 3.3% | 98.5% | 93.7% | 73.9% |
| 100 | yes | 0.0% | 98.5% | 93.7% | 73.6% |

Each volunteer takes the hint here. If some do not, one in the network of the relay stands in, so 0% is
the best case. The same test computes this table.

**Fetch the list again shortly before a meeting.** Devices with the same list met every time, also
after two of the three volunteers were lost.

**One bad node can stop a meeting.** Conflicting hints end the attempt, so a node that answers with a
false hint is enough. The caller asks five: if 5% of the volunteers are bad, `1 - 0.95^5` = 23% of
meetings ask at least one, and 41% if 10% are. A false hint still opens nothing, because the words
have to match at the endpoints.

## Vocabulary for agents and design reviews

Ranked by impact on what gets built. Every link below was verified directly on 2026-12-27.

| Term | Meaning in PeerDrop | Primary source | Ask an agent to… |
| --- | --- | --- | --- |
| 1. **Rendezvous Hashing (HRW)** | Deterministic `argmax` hash mapping a meeting locator to the same `K` volunteers without a coordinator; churn moves only `1/N` keys. | [Thaler & Ravishankar 1998](https://doi.org/10.1109/90.663936) | Implement HRW over opt-in §11.8 entries with 1-per-`/24`/`/48` diversity and prove overlap under 25% list divergence. |
| 2. **Sloppy Quorum (`W/R`)** | Write to top `W = 3` HRW nodes and read top `R = 5` in parallel so meetings succeed despite volunteer drops or partial list sync. | [Dynamo (SOSP 2007)](https://www.allthingsdistributed.com/files/amazon-dynamo-sosp2007.pdf) | Simulate 1–2 operator drops and stale lists; fail closed on conflicting hints, succeed on ≥1 surviving replica. |
| 3. **Anti-Entropy CRDT Membership** | Signed, expiring volunteer entries merged identically in any order (`relays.rs`), removing the need for a central pool server. | [SWIM (DSN 2002)](https://www.cs.cornell.edu/projects/Quicksilver/public_pdfs/SWIM.pdf), [§11.8](protocol/peerdrop-v2.md#118-volunteer-relays-x-relay-list) | Extend §11.8 entries with opt-in `roles` (`relay`, `rendezvous`) while keeping `merge()` commutative and bounded. |
| 4. **Latency Bucketing** | Group probed relays into 50 ms RTT tiers and shuffle inside the best tier so nearby traffic spreads across volunteers. | [Syncthing `dynamic.go`](https://github.com/syncthing/syncthing/blob/main/lib/relay/client/dynamic.go) | Bucket relay probe RTTs in 50 ms steps before choosing home + backup relays. |
| 5. **Peak EWMA & Power of Two Choices (P2C)** | Rank relays by recent observed latency, throughput, and errors across a small random pair instead of trusting claimed bandwidth. | [Finagle](https://twitter.github.io/finagle/guide/Clients.html), [Linkerd](https://linkerd.io/2.16/features/load-balancing/), [Envoy](https://www.envoyproxy.io/docs/envoy/latest/intro/arch_overview/upstream/load_balancing/load_balancers) | Track per-relay observed MB/s and error decay locally; demote slow-uplink relays even when their ping is low. |
| 6. **Hysteresis** | Keep the current home relay until a challenger is meaningfully faster (≥33%), preventing mid-transfer relay flapping. | [iroh `net_report.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh/src/net_report.rs) | Keep home relay stable during active transfers; switch immediately only on probe/keepalive failure. |
| 7. **Happy Eyeballs (RFC 8305)** | Race multiple candidate connections/lookups in parallel or tightly staggered windows and cancel losers once the first succeeds. | [RFC 8305](https://www.rfc-editor.org/rfc/rfc8305.html) | Query `R = 5` HRW nodes in parallel and advertise 2 relays in `r=` links to cut failover from ~60 s to ~6 s. |
| 8. **Crowded Room** | Refuse a third device on an active meeting slot, so later scrapers get no hint. A scraper who comes first still does. | [Magic Wormhole protocol](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/main/server-protocol.md) | Enforce a 2-party slot cap on HTTPS rendezvous nodes while preserving endpoint 3-guess durability. |
| 9. **QUIC Address Discovery** | Relay-assisted public address reflection so ~90% of transfers punch through NAT and move off volunteer relays. | [Tailscale DERP](https://github.com/tailscale/tailscale/blob/main/derp/README.md), [Syncthing Relaying](https://docs.syncthing.net/users/relaying.html) | Enable UDP address discovery on `peerdrop relay` (`#106`) and measure direct vs. relayed transfer share. |
| 10. **Short-lived IP Certificate** | Publicly trusted 6-day TLS cert bound directly to an IPv4/IPv6 address, letting home volunteers join without buying a domain. | [Let's Encrypt (2026-01-15)](https://letsencrypt.org/2026/01/15/6day-and-ip-general-availability) | Allow CA-verified IP-literal relay/directory URLs in §11.8 once ACME `shortlived` IP issuance is verified. |

*(Citation check: 2 unverified links from the initial pass — a 404 MIT PDF for Vivaldi network
coordinates and a 308 Tailscale KB redirect — were cut; every remaining citation returned HTTP
200/202 on 2026-12-27. Network coordinates like Vivaldi are unnecessary at ≤512 volunteers
because probing 12 candidates directly takes <3.5 s with real RTT rather than synthetic error.)*

## Blind spots to guard in the trial

- **Clock skew on time buckets:** phones with clocks drifted by >5 minutes miss a single
  10-minute bucket; always query `[bucket - 1, bucket]` (and `bucket + 1` near boundaries)
  while keeping the absolute 10-minute code expiry strictly on the endpoints.
- **Home IP churn:** residential IPs change; a 6-hour signed entry + 1-hour re-sign handles
  normal churn, and dual-relay `r=` links protect in-flight transfers.
- **Co-located relay + rendezvous correlation:** a volunteer running both roles can link a
  meeting lookup to subsequent relayed traffic. So the listener prefers volunteers in **another
  network** than the relay of its hint. Nobody can prove another operator: one party with servers
  in two networks passes.
- **No-domain port 80/443 limit:** Let's Encrypt IP certificates require inbound port 80 or 443
  for HTTP-01/TLS-ALPN-01; home volunteers whose ISP blocks 80/443 still need a domain (DNS-01)
  or a cheap VPS. Document both paths honestly.
