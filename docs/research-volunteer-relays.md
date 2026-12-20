# Can volunteers on home PCs relay for PeerDrop?

Read on 2026-12-19. Source code is cited by repository, file and tag or commit. "iroh 1.6.0" means the tag [`v1.6.0`](https://github.com/n0-computer/iroh/tree/v1.6.0) of `n0-computer/iroh`, which is byte-identical to the `iroh-relay-1.6.0` crate this project builds against. Claims that could not be confirmed are marked **unconfirmed** and listed again at the end.

## 1. Verdict

**A home PC can relay, but only a minority of them, and relaying is not where most of the speed is.**

- **Condition.** An iroh relay is an HTTPS and WebSocket server on TCP. The home PC must accept inbound TCP from the internet: a public IPv4 address with a forwarded port, or global IPv6 with the firewall opened. Behind carrier-grade NAT it cannot serve at all. In the one live measurement found, 8.3% of peers on a volunteer network were directly reachable.
- **Certificate.** iroh clients verify the relay's TLS certificate against the web authorities, and browsers always do. Without a domain, the working route today is a Let's Encrypt IP-address certificate (six days, needs inbound port 80 or 443). The alternative is a project-run name service such as libp2p.direct, which is hosted infrastructure.
- **How much it matters.** n0 and Tailscale both report that about 9 in 10 connections go direct, so a relay mostly carries a few handshake packets. The volunteer pool only decides speed for the remaining share, and for browser peers, which always relay.
- **Simplest design the evidence supports.** `peerdrop relay` embeds the iroh relay server with a per-client byte rate limit, maps or checks its TCP port, gets an IP certificate, and refuses to announce until an outside check reaches it. Clients take a short candidate list, add it to iroh's relay map, and let iroh's own latency probe choose the home relay. The list comes from a signed seed list, with the DHT as a second source and never the only one.
- **Unproven.** Whether the relay's ACME client can get IP certificates, how many candidates iroh can probe, how long DHT discovery takes, and what share of PeerDrop's own transfers need a relay at all. Each has an experiment in section 10.

## 2. Existing networks compared

| Network | How a volunteer joins | Must be publicly reachable? | How a client finds and ranks relays | What stops a bad or slow relay | Cost and limits for the volunteer | Central piece that remains |
|---|---|---|---|---|---|---|
| **Syncthing relay pool** | Run `strelaysrv`. It joins the default pool on first start. | Yes, inbound TCP (22067, or 443). Has a `-nat` flag for UPnP and NAT-PMP. | Fetches up to 100 random relays from the pool server, measures latency to each, sorts into 50 ms buckets, shuffles inside a bucket. | Pool server connects to the relay and tests it before listing. Entries expire after one hour unless renewed. Traffic is end-to-end TLS. | Operator sets `-global-rate` and `-per-session-rate`. No default limit. | One pool server, `relays.syncthing.net`. |
| **Tor relays** | Run `tor` as a non-exit relay. Appears in the public directory. | Yes. Public IPv4, direct or by port forwarding, stable for at least 3 hours. | Clients read the consensus from directory authorities and weight by measured bandwidth. | Bandwidth authorities measure each relay. A new relay gets almost no use for 3 days. | Minimum 10 Mbit/s, 100 GB a month, about 7000 concurrent connections. | Hardcoded directory authorities. |
| **Tor Snowflake** | Install a browser add-on or run a standalone proxy. | No. Works behind NAT through WebRTC. A full-cone NAT is recommended. | A broker hands a proxy to each user. Matching details **unconfirmed**. | **Unconfirmed.** | Light. Runs in a browser tab. | Broker and bridge run by Tor. |
| **I2P** | Every router relays by default. | No. Firewalled routers are reached through introducers. | Routers read peer records from the netDb and rank peers by their own measurements. | Claimed bandwidth is not trusted. Selection uses observed speed and capacity only. Tunnels last 10 minutes. | Default share class is 12 to 48 KBps. Floodfill turns on only with high limits. | Hardcoded reseed URLs run by volunteers. |
| **libp2p circuit relay v2** | Any node that detects it is publicly reachable can run the relay service. | Yes for the relay. | AutoRelay takes candidates from a static list or a peer source such as the DHT. Relay choice is random. | Hard limits per relayed connection, then hole punching (DCUtR) moves traffic off the relay. | go-libp2p defaults: 2 minutes and 128 KiB each way per connection, 128 reservations, 8 per IP. | DHT bootstrap nodes. For browser TLS, the libp2p.direct name service. |
| **BitTorrent DHT (BEP 5, BEP 44), pkarr** | `announce_peer` under a 20-byte key, or `put` a signed item. | No to announce. The address announced must be reachable to be useful. | `get_peers` returns IPv4 address and port pairs. No ranking. | A write token binds an announce to the sender's IP. BEP 44 items are signed. Nothing checks that a peer is a working relay. | Re-announce hourly. Items may expire after 2 hours. | Hardcoded bootstrap nodes. |
| **iroh public relays (baseline)** | Not open to volunteers. Run by n0. | Yes. | Four hostnames compiled into iroh. The endpoint probes them and keeps the fastest as home relay. | Operator rate limits and blocks abusers. | n/a | n0. |

Sources for each cell are in sections 3 to 8. One pattern holds in every row: **no network is free of a small fixed part.** Each has a pool server, directory authorities, reseed hosts, a broker or bootstrap nodes.

## 3. What an iroh relay needs (iroh 1.6.0)

**Ports.** The defaults are HTTP on 80, HTTPS on 443, QUIC address discovery on UDP 7842 and metrics on 9090 ([`iroh-relay/src/defaults.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh-relay/src/defaults.rs)). All are configurable. The relay itself is HTTP and WebSocket over TCP. Only address discovery uses UDP.

**TLS and ACME.** Certificate modes are `Manual`, `LetsEncrypt` and `Reloading`. `LetsEncrypt` needs at least one hostname and a contact email, and uses the `tokio-rustls-acme` crate. The ACME directory can be replaced with an environment variable ([`iroh-relay/src/main.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh-relay/src/main.rs), `CertMode`, `TlsConfig`, lines near 754). The official example uses a hostname and Let's Encrypt ([iroh docs, Self-hosted](https://docs.iroh.computer/iroh-services/relays/self-hosted)).

**QUIC address discovery needs TLS.** The config says `tls` "must exist if `enable_quic_addr_discovery` is `true`" ([`main.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh-relay/src/main.rs), `Config`). Address discovery is what tells a peer its public address, so a relay without TLS helps hole punching less.

**Plain HTTP works outside dev mode.** With no `tls` section the server "will serve all services over plain HTTP" (same file). The client turns `http` into `ws` and skips TLS only for the `http` and `ws` schemes ([`iroh-relay/src/client/tls.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh-relay/src/client/tls.rs), `use_tls`). File bytes stay encrypted end to end, but the relay handshake and endpoint ids cross the network in clear, and there is no address discovery.

**A relay by IP address.** The TLS server name is built from the URL's host with `rustls::pki_types::ServerName::try_from` (same file, `tls_servername`). That type accepts IPv4 literals, so `https://203.0.113.5:8443/` is a legal relay URL whose certificate must name that IP. A bracketed IPv6 literal does not: `Url::host_str` returns `[::1]` with its brackets, and `ServerName::try_from` in `rustls-pki-types` 1.16.0 (`src/server_name.rs`) tries a DNS name and then a bare IP address, with no handling of brackets. So `tls_servername` returns nothing and an `https://[v6]:port/` relay URL cannot connect. This is read from the source and was not run.

**Self-signed or pinned certificates.** `CaTlsConfig` offers the Mozilla roots, the system store, `custom_roots` ("only trusts the explicitly set root certificates"), extra roots, and `custom_server_cert_verifier` for a caller-supplied verifier. Skipping verification exists only in tests ([`iroh-relay/src/tls.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh-relay/src/tls.rs)). The endpoint builder takes it through `ca_tls_config` ([`iroh/src/endpoint.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh/src/endpoint.rs)). So a native client can trust a self-signed relay certificate or pin a key. PeerDrop's `--ca` already uses this. A browser cannot.

**Access control.** The server binary has five modes: everyone (default), allow list of endpoint ids, deny list, shared bearer token, and an HTTP callout that is asked once per connecting endpoint ([`iroh-relay/README.md`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh-relay/README.md)). An embedder can supply its own `AccessControl`, which sees each connection start and end ([`iroh-relay/src/server.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh-relay/src/server.rs), `AccessControl`).

**Rate limiting.** There is one working limit: bytes per second read from each client connection, with an optional burst. It is off by default on a self-hosted relay. When the bucket is empty the relay stops reading, so the client feels backpressure and nothing is dropped. The limits on new connections "are reserved but not yet enforced" ([iroh docs, Rate Limiting](https://docs.iroh.computer/relays/rate-limiting); `Limits` in [`server.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh-relay/src/server.rs)). There is no global limit, no per-connection byte cap and no time cap.

**Relay protocol version 3.** It "binds the client's handshake signature to the dialed URL" and needs `relay_urls` set on the server. Unset, they are derived from `tls.hostname` ([`main.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh-relay/src/main.rs), `relay_urls`, `min_protocol_version`). A relay known by IP address must set `relay_urls` itself.

**n0's public relays.** They are "suitable for development and hobby use only", have no uptime guarantee, and are rate limited ([iroh docs, Public Relays](https://docs.iroh.computer/iroh-services/relays/public)). "The exact rate limits aren't published today" ([Rate Limiting](https://docs.iroh.computer/relays/rate-limiting)).

**Relay list at runtime.** `Endpoint::insert_relay` and `remove_relay` change the relay map of a running endpoint ([`endpoint.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh/src/endpoint.rs)). A test in that file, `removed_relay_stops_being_home_relay`, shows the home relay changing while running.

**Home relay choice is built in.** The endpoint probes each relay in its map over HTTPS and QUIC ([`iroh/src/net_report/probes.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh/src/net_report/probes.rs)) and prefers the lowest latency seen in the last five minutes. It keeps the old relay unless the new one is at least a third faster ([`iroh/src/net_report.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh/src/net_report.rs), `add_report_history_and_set_preferred_relay`).

## 4. Home reachability

**The relay needs inbound TCP.** This follows from section 3. Hole punching does not help: it is a UDP technique between two peers that already share a relay ([iroh docs, NAT Traversal](https://docs.iroh.computer/concepts/nat-traversal)).

**iroh's port mapper does not cover it.** iroh asks the router for a port through UPnP, PCP and NAT-PMP, but for its own UDP socket: the `portmapper` crate's default is "all port mapping protocols are enabled for UDP" (`portmapper` 0.20.2, `src/lib.rs`, `Config`). The same crate has a `Protocol::Tcp` option. The `iroh-relay` crate does not depend on `portmapper` at all (its `Cargo.toml` at v1.6.0). So `peerdrop relay` would have to request the TCP mapping itself. Syncthing's relay does exactly this with its `-nat` flag ([Syncthing docs, strelaysrv](https://docs.syncthing.net/users/strelaysrv.html)).

**Carrier-grade NAT rules a home out.** A peer-reviewed study found carrier-grade NAT in 17 to 18% of the access networks it could see, and in more than 90% of cellular networks ([Richter et al., IMC 2016](https://arxiv.org/abs/1605.05606)). In the same study, where UPnP gave the router's outside address, 83% were public addresses and 17% pointed to more than one NAT. These numbers are from 2016.

**Few peers are reachable in practice.** A 2026 live measurement of the IPFS DHT classed 43,684 peers: 8.3% were directly reachable (public or full-cone NAT). The authors put NAT prevalence at about 91% ([ProbeLab, "Can libp2p punch through NATs?"](https://probelab.io/blog/can-libp2p-punch-through-nats/)). IPFS peers are not only home PCs, so this is an upper hint, not a home figure.

**Tor asks for the same thing and warns about routers.** "Every relay needs a public IPv4 address, either directly on the host (preferred) or via NAT and port forwarding." The address should stay unchanged for at least 3 hours. A non-exit relay should handle 7000 concurrent connections, which "can overwhelm consumer-level routers" ([Tor, Relay requirements](https://community.torproject.org/relay/relays-requirements/)). People who cannot meet this are sent to Snowflake.

**IPv6.** A global IPv6 address avoids NAT, but the home router's firewall still has to admit the port. No measurement of how often it does was found. **Unconfirmed.**

**Syncthing's usage data** could not be read: `data.syncthing.net` refused the connection. **Unconfirmed.**

## 5. Certificates without a domain

**Let's Encrypt IP certificates are generally available.** Since 15 January 2026. They are valid for 160 hours, cover IPv4 and IPv6, and must use the `shortlived` profile ([Let's Encrypt, 2026-01-15](https://letsencrypt.org/2026/01/15/6day-and-ip-general-availability)). The ACME client must support profiles, and "you can't use the DNS challenge method to prove your control over an IP address; only the http-01 and tls-alpn-01 methods can be used" ([Let's Encrypt, 2025-07-01](https://letsencrypt.org/2025/07/01/issuing-our-first-ip-address-certificate)). Both challenges arrive on port 80 or 443, so the volunteer must be able to forward one of those.

**Home addresses change.** The same post notes that a residential provider "most likely doesn't guarantee that your IP address will stay the same". Each change needs a new certificate, and every link that names the old address stops working.

**Whether iroh-relay can do this itself is unconfirmed.** It depends on `tokio-rustls-acme` supporting profiles and IP identifiers. The fallback is an outside ACME client writing files for `cert_mode = "Manual"` or `"Reloading"`. Certbot 5.4 can request these certificates ([Let's Encrypt, 2026-03-11](https://letsencrypt.org/2026/03/11/shorter-certs-certbot), as reported by search; not opened).

**Project-issued names (libp2p AutoTLS).** A public service at `libp2p.direct` gives each peer a wildcard Let's Encrypt certificate for `*.<PeerID>.libp2p.direct`. The peer proves its identity to a broker, the broker tests "public reachability of PeerID and Multiaddrs" and publishes the DNS-01 record. The DNS server answers `1-2-3-4.<PeerID>.libp2p.direct` with `1.2.3.4` ([`ipshipyard/p2p-forge` README, commit `1743bb9549`](https://github.com/ipshipyard/p2p-forge/blob/main/README.md)). This works in browsers and survives address changes. It needs someone to run the DNS server and the broker.

**Plex** states that it "teamed up with Let's Encrypt" to give each media server a certificate ([Plex support](https://support.plex.tv/articles/206225077-how-to-use-secure-server-connections/)). The mechanism behind `plex.direct` was not confirmed in this pass. **Unconfirmed.**

**Pinning.** Syncthing avoids certificate authorities: a relay URL carries the relay's device id, `relay://host:port/?id=<relay device ID>`, and the relay's self-made certificate is checked against it ([Syncthing docs, Relaying](https://docs.syncthing.net/users/relaying.html)). iroh allows the same on native clients through a custom verifier (section 3).

**Browsers.** A WebSocket connection fails if "the server certificate can't be verified" ([WHATWG WebSockets](https://websockets.spec.whatwg.org/)). Pinning and private roots are not available to a page. So a browser peer needs a relay with a publicly trusted certificate: an IP certificate or a project-issued name. That a page served over HTTPS cannot open `ws://` to a plain-HTTP relay is standard behaviour but was not confirmed against specification text here. **Unconfirmed.** iroh's own docs note that all browser connections "need to flow via a relay server" ([iroh docs, WebAssembly and browsers](https://docs.iroh.computer/deployment/wasm-browser-support)).

## 6. How existing volunteer networks work

### Syncthing relay pool

- **Join.** "Anyone can run a relay server, and it will automatically join the relay pool." Flags set the listen port, an external address, UPnP or NAT-PMP mapping, a global and a per-session rate limit, and a token for private use ([strelaysrv docs](https://docs.syncthing.net/users/strelaysrv.html)).
- **Admission.** The pool server rejects a relay whose advertised address differs from the address it connected from, unless it proves its id by certificate. Then it opens a test connection to the relay (`client.TestRelay`). Entries are evicted after one hour ([`syncthing/syncthing`, `cmd/infra/strelaypoolsrv/main.go`, commit `1a60455727`](https://github.com/syncthing/syncthing/blob/main/cmd/infra/strelaypoolsrv/main.go)).
- **Client choice.** The pool returns at most 100 relays, shuffled. The client measures latency to each, groups them in 50 ms buckets, shuffles each bucket and tries them in order ([`lib/relay/client/dynamic.go`](https://github.com/syncthing/syncthing/blob/main/lib/relay/client/dynamic.go), same commit).
- **Bad relays.** The relay carries TLS between the two devices and "is completely meaningless to the relay" ([relay protocol](https://docs.syncthing.net/specs/relay-v1.html)). Nothing in the sources ranks relays by throughput. Syncthing "will periodically retry a direct connection" and leaves the relay when one works ([Relaying](https://docs.syncthing.net/users/relaying.html)).
- **Size today.** The pool listed 993 relays on 2026-12-19. Of 925 that reported statistics, 222 set a global rate limit and 67 a per-session limit. 872 listened on port 22067 and 65 on 443. The median relay reported 443 in the 60-minute slot of its `kbps` field ([live data, `relays.syncthing.net/endpoint/full`](https://relays.syncthing.net/endpoint/full)). The docs warn that relayed transfer "is much lower than a direct connection would allow".

### Tor

- **Join.** A relay needs a public IPv4 address, 10 Mbit/s at least (16 recommended), 100 GB of traffic a month at least, and should be up most of the day ([Relay requirements](https://community.torproject.org/relay/relays-requirements/)).
- **Find and rank.** Directory servers are "hardcoded and trusted, and operated by known entities" ([I2P's description of Tor](https://geti2p.net/en/docs/how/network-database)). Bandwidth authorities "do active measurements of each relay, and the directory authorities adjust the consensus bandwidth". This replaced self-reported bandwidth, which "made it cheap for even a small adversary to attract a lot of traffic by simply lying" ([Tor blog, lifecycle of a new relay](https://blog.torproject.org/lifecycle-of-a-new-relay/)).
- **Ramp-up.** A new relay is unmeasured for days 0 to 3 and "gets roughly no use" (same post, 2013). The current scanner was not checked. **Unconfirmed.**

### Tor Snowflake

Volunteers install a browser add-on or run a standalone proxy. The site counted 127,599 proxies when read ([snowflake.torproject.org](https://snowflake.torproject.org/)). The standalone guide recommends a full-cone NAT or no NAT ([Tor, standalone Snowflake proxy](https://community.torproject.org/relay/setup/snowflake/standalone/)). It is the one model here that takes volunteers behind NAT. It does so with WebRTC between user and proxy, and Tor runs the broker. The broker specification returned HTTP 403, so how users are matched to proxies is **unconfirmed**.

### I2P

- **Join.** Relaying is part of every router. The FAQ says a router that shares bandwidth "will route more traffic for other routers" ([I2P FAQ](https://geti2p.net/en/faq)). Routers publish a bandwidth class. The default class is L, 12 to 48 KBps shared ([Network Database](https://geti2p.net/en/docs/how/network-database)).
- **Bootstrap.** Volunteers publish router records on the ordinary web "and the URLs of these directories are hardcoded in I2P" (same page).
- **Floodfill.** It "is automatically enabled only on routers that are configured with high bandwidth limits", and floodfills "have no central authority" (same page).
- **Ranking.** "Claimed bandwidth is untrusted." Selection uses each router's own observations of speed and capacity, and tunnels last 10 minutes ([Peer Profiling and Selection](https://geti2p.net/en/docs/how/peer-selection)).
- **Behind NAT.** A firewalled router publishes introducers that relay the first packet ([SSU](https://geti2p.net/en/docs/transport/ssu)).

### libp2p circuit relay v2, AutoRelay, DCUtR

- **Join.** `EnableRelayService` runs a relay "if we detect that we're publicly reachable" ([`libp2p/go-libp2p`, `options.go`, commit `b7907d2e0b`](https://github.com/libp2p/go-libp2p/blob/master/options.go)).
- **Limits.** The specification introduced "limited relays" with "a limited duration and data cap", because unlimited relays needed "dedicated hosts with significant hardware and bandwidth costs" ([circuit v2 spec, commit `d017f46a3a`](https://github.com/libp2p/specs/blob/master/relay/circuit-v2.md)). go-libp2p defaults: 2 minutes and 128 KiB in each direction per relayed connection, reservations valid 1 hour, 128 reservations, 16 circuits per peer, 8 reservations per IP and 32 per ASN ([`p2p/protocol/circuitv2/relay/resources.go`](https://github.com/libp2p/go-libp2p/blob/master/p2p/protocol/circuitv2/relay/resources.go)).
- **Find.** AutoRelay needs "a list of static relays" or a peer source function ([`options.go`](https://github.com/libp2p/go-libp2p/blob/master/options.go)).
- **Leave the relay.** DCUtR has both peers exchange addresses over the relay, measure the round trip and dial at the same moment ([DCUtR spec](https://github.com/libp2p/specs/blob/master/relay/DCUtR.md)).
- **Measured.** Hole punching succeeded in 70% (plus or minus 7.1%) of 4.4 million attempts, given a relay reservation. Success "is independent of relay characteristics" ([Trautwein et al., IMC 2026](https://arxiv.org/abs/2604.12484)). About 36% of NAT'd peers "never secure a relay reservation" ([ProbeLab](https://probelab.io/blog/can-libp2p-punch-through-nats/)).

### BitTorrent DHT and pkarr as a rendezvous

- **`announce_peer`.** A node stores its own contact under a 20-byte key. The write token is checked "against the querying node's IP address", to stop a host "signing up other hosts". A contact is 6 bytes: IPv4 address and port ([BEP 5](https://www.bittorrent.org/beps/bep_0005.html)).
- **`get_peers` returns a sample.** The library iroh uses returns `Vec<SocketAddrV4>` and warns that "each node of the network will only return a random subset (usually 20)" (`n0-mainline` 0.7.2, `src/dht.rs`).
- **BEP 44.** Mutable items are signed with ed25519 and addressed by the key and an optional salt. A value over 1000 bytes may be refused. Items "MAY expire in 2 hours" and "SHOULD be re-announced once an hour" ([BEP 44](https://www.bittorrent.org/beps/bep_0044.html)).
- **pkarr.** It publishes signed DNS records under a public key as BEP 44 items. Browsers cannot speak the DHT and need "an HTTP-to-DHT gateway" ([`pubky/pkarr` README](https://github.com/pubky/pkarr/blob/main/README.md)). `iroh-mainline-address-lookup` uses the same mechanism per endpoint id and republishes hourly (`iroh-mainline-address-lookup` 0.6.1, `src/lib.rs`).
- **Signed peers.** `n0-mainline` has `announce_signed_peer`, which stores a public key instead of an address. It sits behind the `unstable_signed_peers` feature and its specification is a draft outside the BEP series (`n0-mainline` 0.7.2, `src/dht.rs`, `Cargo.toml`). How many DHT nodes store such announces is **unconfirmed**.
- **Bootstrap.** The DHT client ships four default bootstrap nodes (`n0-mainline` 0.7.2, `src/actor/config.rs`).

## 7. Needing less relaying

**Most connections go direct.** iroh: "roughly 9 out of 10 networking conditions allow a direct connection" ([iroh docs, Relays](https://docs.iroh.computer/concepts/relays)). Tailscale: "success rates for direct NAT traversal well north of 90% in typical conditions" ([Tailscale blog](https://tailscale.com/blog/nat-traversal-improvements-pt-1)). libp2p: 70% (section 6). ProbeLab remarks that it has not "seen a study backing" the figures above 90%. Neither n0 nor Tailscale publishes the data.

**Tailscale's answer to slow relays is the user's own device.** A peer relay "listens for incoming relay traffic on a specified UDP port", which "must be accessible from other devices" ([Tailscale docs, Peer relays](https://tailscale.com/kb/1591/peer-relays)). Reachability is again the condition.

**A signalling-only relay is not a mode of iroh's relay.**

- The relay cannot tell the two kinds of packet apart. It "simply forwards encrypted packets between nodes without knowledge of whether they contain application data or coordination messages" ([iroh docs, NAT Traversal](https://docs.iroh.computer/concepts/nat-traversal)).
- `enable_relay = false` turns forwarding off completely and leaves only address discovery, "useful for holepunching-only relay servers" ([`main.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh-relay/src/main.rs), `Config`). Peers then need another way to exchange addresses.
- The per-client rate limit is the nearest tool. A low limit lets the handshake through and makes relayed payload slow. It throttles and never cuts off.
- A libp2p-style cap, so many bytes and then reset, is not in the relay. It would need a change to the server, or a wrapper that counts bytes. The `AccessControl` hook sees only connect and disconnect.
- The client side already exists in PeerDrop: the `payload_relay` permission. A volunteer relay cannot verify that a client honours it.

## 8. Risk to the volunteer and to users

**What the operator sees.** n0 states it for its own relays: "source and destination IP addresses, connection times, and the amount of data transferred", and not content ([iroh docs, Public Relays](https://docs.iroh.computer/iroh-services/relays/public)). Syncthing says the same of its relays: "the relay knows your IP and device ID" and "can see the amount of traffic flowing between devices" ([Relaying](https://docs.syncthing.net/users/relaying.html)). In iroh each client authenticates with its endpoint id, and each forwarded datagram names the destination endpoint id ([`iroh-relay/src/protos/relay.rs`](https://github.com/n0-computer/iroh/blob/v1.6.0/iroh-relay/src/protos/relay.rs)). A volunteer relay therefore learns which endpoint ids talk, from which addresses, when and how much.

**What users risk.** A relay can drop or slow traffic and log the metadata above. It cannot read or change file bytes. n0 itself recommends "against using public relays for sensitive or confidential data". PeerDrop's `private_only` and `direct_only` policies remain the answer for such users.

**Bandwidth.** A self-hosted relay has no limit unless one is set (section 3). Every relayed byte comes down the volunteer's line and goes up it again, so the slower direction of a home line bounds each transfer. This is arithmetic, not a measurement.

**Legal and abuse exposure.** Tor's guidance separates relays that send traffic to third parties from those that do not. "Guard and middle relays usually do not receive abuse complaints. However, all relays are listed in the public Tor relay directory, and as a result, they may be blocked by certain services" ([Tor, Types of relays](https://community.torproject.org/relay/types-of-relays/)). Middle relays "do not directly forward traffic to the Internet and so can't be easily mistaken for the origin of allegedly unlawful content", but "we cannot guarantee that you will never face any legal liability" ([EFF Tor legal FAQ, hosted by Tor](https://community.torproject.org/relay/community-resources/eff-tor-legal-faq/)). A PeerDrop relay is in the middle-relay position: it only forwards between two endpoints that both connected to it. Its address would be public in any list or DHT. Syncthing's documentation gives relay operators no legal guidance that this pass found.

## 9. What contradicts the sketch

The sketch: `peerdrop relay` runs an iroh relay and announces on the mainline DHT under a well-known key. Clients look up candidates, probe them, pick the fastest and put it in the link's `r=`. A seed list ships in the binary.

**Supported.**

- Running an iroh relay inside a command. The server is a library with access control and rate limits (section 3).
- Giving clients relays at runtime, and choosing by latency. iroh already does the probing and the choice (section 3).
- A seed list. Every network compared ships one fixed piece (section 2).
- Announcing on the DHT without owning a name. `announce_peer` exists in the library already in the dependency tree (section 6).

**Contradicted or missing.**

1. **"Anyone on a home PC" is too wide.** The relay needs inbound TCP. Carrier-grade NAT, a router without port mapping, or a closed IPv6 firewall each exclude a home, and the one live figure for directly reachable peers is 8.3% (section 4). The sketch needs an outside reachability check before a relay announces. Syncthing's pool and libp2p.direct both test first.
2. **The certificate is the hard part and the sketch does not mention it.** A DHT announce yields an IPv4 address and a port, not a name. The relay must then hold a certificate for that IP. Let's Encrypt issues them, but only for six days and only with inbound port 80 or 443 (section 5).
3. **`announce_peer` is IPv4 only and unsigned.** IPv6-only volunteers cannot be found this way. Anyone can announce under the well-known key, so the candidate list can be filled with dead or hostile addresses, limited only by how many IPs the attacker holds. Lookups return a random sample (section 6). Syncthing and Tor both put a tester between the volunteer and the client.
4. **"Pick the fastest" by latency is not "fast transfers".** iroh and Syncthing rank by round-trip time. Neither measures throughput. Tor moved from claimed to measured bandwidth because the claim was abused, and I2P trusts only its own measurements (section 6). A home relay with low latency and a slow uplink would win and then crawl.
5. **Probing costs something.** iroh probes every relay in its map. Syncthing caps the list at 100. The sketch needs a small cap on candidates. How iroh behaves with a large map is **unconfirmed**.
6. **A relay in `r=` must outlive the link.** A home address can change, and then the link's relay is gone. Tor asks for 3 hours of stability and Let's Encrypt warns about the same thing (sections 4 and 5). Long-lived links need a stable relay beside the volunteer one, or a lookup by endpoint id.
7. **Browser peers cannot use the DHT.** They need the list from an HTTP source, and only relays with publicly trusted certificates (sections 5 and 6).
8. **Relays are rarely the bottleneck.** With about 9 in 10 connections direct, a volunteer pool changes the speed of a minority of transfers (section 7). The pool's value is independence from n0's free tier, which is "for development and hobby use only", more than raw speed.
9. **No protection for the volunteer by default.** The relay is unlimited unless told otherwise, and has no byte cap (sections 3 and 7). `peerdrop relay` must set a per-client limit itself. A global limit, which 222 of 925 Syncthing operators set, does not exist in iroh's relay.

## 10. Open questions that need an experiment

| Question | Experiment |
|---|---|
| Can the embedded relay get a Let's Encrypt IP certificate? | Against Let's Encrypt staging, request a certificate for a public IPv4 with the relay's `LetsEncrypt` mode and the `shortlived` profile. If it fails, repeat with an outside ACME client and `cert_mode = "Reloading"`, and watch a renewal. |
| Does an IP-literal relay URL work end to end? | Start two native peers with `--route-policy private_only --relay https://<ip>:<port>/`, on IPv4 and on bracketed IPv6. Confirm the relayed path and protocol v3 with `relay_urls` set to the IP form. |
| Can a browser peer use such a relay? | Load the web peer from its HTTPS page and connect through `wss://<ip>:<port>` with the IP certificate. Repeat against a plain-HTTP relay to record the failure. |
| How many homes can serve? | Ship a `peerdrop relay --check` that asks the router for a TCP mapping with the `portmapper` crate and has an outside host dial back. Collect pass or fail by cause (no mapping, CGNAT, IPv6 only) from willing testers. |
| How long does DHT discovery take, and how stale is it? | Announce three test relays under a test key. From other networks, measure time to first candidate, how many of the three come back, and how long a stopped relay is still returned. |
| Can the list be poisoned cheaply? | From a handful of addresses, announce non-relays under the test key. Measure how many bad candidates a client receives and how long probing them delays the first connection. |
| How many candidates can iroh hold? | Give an endpoint 5, 20 and 50 relays with `insert_relay`. Measure time to a home relay, probe traffic, and how often the home relay changes. |
| What does a home relay deliver? | Relay a 1 GB transfer through a volunteer relay on a typical home line, with both peers forced off direct paths. Compare with n0's public relay and with the volunteer's measured uplink. |
| Does latency predict throughput? | For each test relay, record the probe latency and the relayed throughput from the previous experiment. Check whether the fastest by latency is the fastest by bytes. |
| Does a low rate limit make a usable signalling-only relay? | Set `limits.client.rx` to 32 kB/s. Measure hole-punch success and time to a direct path on easy and hard NAT pairs, and the payload speed when punching fails. |
| What happens when the relay's address changes? | Create a link with a volunteer relay in `r=`, change the relay's address, and open the link. Record the error, and whether a second relay or a lookup recovers it. |
| How often does PeerDrop relay payload today? | Add an allowlisted trace fact for "payload went by relay" and count it over the existing device tests and real use. This sizes the whole problem. |

## 11. First measurement: one home relay, 2026-12-19

One home PC (Intel i5-4460, 8 GB, Ubuntu) on a fibre line, behind one router with a public IPv4 address. Everything below is one machine and one line, with few runs.

- **Port mapping.** The router answered none of UPnP, NAT-PMP and PCP (`tailscale netcheck`, "PortMapping" empty). The port was forwarded by hand in the router's admin page. An outside service then reached it.
- **Ports 80 and 443 were already forwarded to another machine**, so the IP-certificate experiment could not run here.
- **No loopback.** From inside the network, the public address did not answer on any forwarded port. Devices at home cannot use the home relay by its public address.
- **The line.** One upload stream to Cloudflare ran at 9.3 and then 21 MB/s.
- **The relay on loopback.** `web relay-speed` (two endpoints with only the relay and no IP transport, relay over plain HTTP) sent 64 MiB in 1.30, 1.92 and 0.85 s, which is 33 to 75 MiB/s, with the relay and both peers on this PC.
- **The relay from outside.** The same command on a GitHub-hosted runner, against this PC's relay over plain HTTP: 64 MiB in 12.8, 8.6 and 10.5 s, and 256 MiB in 39.9 s. That is 5.0 to 7.4 MiB/s. A TCP connection from the runner took 75 ms. Both peers were on the runner, so each byte crossed the home line twice, down and up.

So the relay software was not the limit on this PC. Whether the line or the 75 ms path was is not known: no run compared a nearer runner, n0's public relay, or parallel streams.

## 12. An idea from Freenet for the relay list

Read on 2026-12-19: the [Freenet tutorial](https://freenet.org/build/manual/tutorial/), its [component overview](https://freenet.org/build/manual/components/overview/) and [UI page](https://freenet.org/build/manual/components/ui/), and the [FAQ](https://freenet.org/about/faq/). The contracts and delegates pages were not read.

**What Freenet is.** A shared key-value store for apps without servers. It is not a file transfer system: no page read mentions files or large data. It "does not claim to be an anonymity system". The tutorial says the public network "is under active development", and a user needs a node installed, "about 75 MB on Linux x86-64" ([overview](https://freenet.org/build/manual/components/overview/)). So PeerDrop should not depend on it.

**The rule worth borrowing.** "Contract state must form an idempotent commutative monoid: updates can be applied in any order" ([tutorial](https://freenet.org/build/manual/tutorial/)). Peers sync by sending a summary of what they hold and receiving only the difference (`summarize_state`, `get_state_delta`, same page).

**How it would apply to a relay list.** This is a proposal, not something a source states.

- Each relay signs its own entry with its key: its URL, a time, and its limits.
- The list is a set of such entries. Merging two lists keeps, for each relay key, the valid entry with the latest time, and drops entries past their expiry. That merge gives the same result in any order and however often it runs.
- Any two peers, or a peer and a relay, can sync the list by summary and difference. No single server has to hold it.

**What it would fix.** Section 9 found that a DHT announce is unsigned, so the candidate list can be filled with dead or hostile addresses. Signed entries cannot be forged for another relay's key. It could also replace the single pool server that Syncthing needs.

**What it does not fix.** A signature proves who wrote an entry, not that the relay works or is honest. One party can still make many keys. Syncthing and Tor put a tester between the volunteer and the client for that reason (section 6), and a signed list would still need probing by the client, or a tester, before a relay is used. A first peer also needs some place to get its first copy of the list.

**Open question.** Compare a signed, mergeable list against a Syncthing-style pool server on three points: how a new peer gets its first list, how many bad entries a client receives under a cheap flood, and how long a stopped relay stays listed.

## 13. Home relay against the public relay, 2026-12-19

One GitHub-hosted runner (Linux) measured three relays in one job, with `web relay-speed` for two native endpoints and `browser.bench_relay` for the page in Chromium (64 MiB, three runs, OPFS). The home relay is the PC of section 11, over plain HTTP. Speeds are in MB/s (10^6 bytes). A TCP connection from the runner to the home took 52 to 63 ms.

| Relay | Native, 64 MiB | Native, 256 MiB | Page receives |
|---|---|---|---|
| On the runner (loopback) | 77.9, 78.4, 79.0 | not run | 10.3, 11.2, 11.5 |
| Home PC | 9.3, 9.6, 10.9 | 10.6 | 8.2, 8.5, 8.7 |
| n0 public, `use1-1.relay.n0.iroh.link` | not done in 240 s, three times | not run | not done in 600 s |

- **n0's public relay carried 8 MiB in 67.9 s, which is 0.12 MB/s.** That was the only transfer through it that finished. The runner connected to it in 24 to 121 ms. Whether n0 limits every client this way, or this runner's address, is not known: n0 does not publish its limits (section 3). In an earlier job with no time limit, the same step ran for about 50 minutes without finishing.
- **The same limit shows from a home line.** From the home PC, 8 MiB through `use1-1` took 69.0 s and through `usw1-1` 74.9 s: 0.12 and 0.11 MB/s. Three vantage and relay pairs within a tenth of each other look like a rate limit, not congestion.
- **The home relay cost nothing measurable over the line itself.** A plain download of the same 64 MiB from the home PC to the runner ran at 12.3, 9.0 and 6.9 MB/s.
- **The page is its own limit near 11 MB/s.** Through the home relay it reached about three quarters of that.

One runner, one home, one public relay and one day. The home figures of section 11 came from another runner and were lower (5.0 to 7.4 MiB/s at 75 ms).

## Claims not confirmed

- That `tokio-rustls-acme`, as used by iroh-relay 1.6.0, supports ACME profiles and IP identifiers.
- How iroh performs with a relay map of dozens of entries.
- n0's actual rate limits on its public relays (stated as unpublished).
- Syncthing usage data on reachability (`data.syncthing.net` refused the connection).
- How often home IPv6 firewalls admit inbound connections, and current UPnP availability on home routers (the only figure is from 2016).
- Snowflake's broker matching by NAT type (specification returned 403).
- The `plex.direct` mechanism beyond Plex's statement that it works with Let's Encrypt.
- That browsers refuse `ws://` from an HTTPS page, against specification text; and that browsers accept IP-address certificates for WebSocket. Both are expected but were not read from a source.
- Certbot's support for IP certificates (search result only, page not opened).
- How widely `announce_signed_peer` is stored by DHT nodes.
- Tor's current bandwidth scanner (the source is a 2013 post).
- That Syncthing gives relay operators no legal guidance anywhere (none found in its docs).
- The published hole-punching rates of n0 and Tailscale are first-party statements without data.
