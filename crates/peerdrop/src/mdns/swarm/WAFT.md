# Vendored swarm-discovery

Copied from the crates.io release `swarm-discovery` 0.6.6 (https://github.com/rkuhn/swarm-discovery), licensed Apache-2.0 (see `LICENSE.Apache_2.0`). The module includes its inline unit tests. Standalone examples, integration tests and repository tooling are omitted.

Waft's patches, each marked "Changed by Waft" or "Added by Waft" in the source:

1. `receiver.rs`: the receive buffer holds 65,535 bytes instead of 1,472. Windows fails a receive that doesn't fit (error 10040) instead of truncating it, which stopped discovery for good.
2. `sender.rs`: the first PTR query goes out 10–30 ms after start instead of after a full `tau` (700–770 ms for `Discoverer::new_interactive`, which iroh's mDNS lookup uses). When our records first become ready, or their TXT attributes change, we announce them unsolicited (RFC 6762 §8.3) after 10–30 ms of jitter. Announcements are debounced (changes while one is scheduled join it) and keep at least 200 ms from the last announcement or answer. Tests: `sender::tests` and the "Added by Waft" tests in `mod.rs`.
3. `receiver.rs` ("Changed by PeerDrop"): services and addresses are read from the answers and the additionals alike. The cache-flush bit in their class is ignored. Upstream reads each from the one section its own sender uses and refuses that bit, so it never saw a peer that a standard DNS-SD responder, such as python-zeroconf, advertises. Test: `receiver::tests`.
4. `mod.rs`: on Windows, without a list of interfaces, discovery uses every IPv4 interface that is up instead of only the one with the lowest metric. With Tailscale on, that one was the tunnel, so nothing on the Wi-Fi was found. It lists them when it starts, so start discovery again when the addresses change.
5. `sender.rs`: an answer that arrives from several networks counts once. A device stays quiet when it has heard two others answer, and counted the same one twice. Test: `an_answer_heard_on_two_networks_counts_once`.
6. `receiver.rs`, `updater.rs` and `sender.rs` ("Added by PeerDrop"): one datagram names at most 32 services and 64 addresses for each, at most 256 peers are remembered, and the random wait before a question or an answer is at most 2 s. Upstream has no such limits, so one packet of invented names could hold up discovery for minutes. When the table is full, the peer heard longest ago makes room. Somebody who keeps sending invented names can still push real ones out for as long as that lasts; a link does not need discovery. Tests: `receiver::tests`, `updater::tests` and `sender::tests`.
7. `socket.rs` ("Changed by PeerDrop"): IPv4 announcements have a hop limit of 1 instead of 16, so no router passes them on.

PeerDrop ships these files as a private module. The parent module adapts the
production code of [iroh-mdns-address-lookup 0.6.1](https://crates.io/crates/iroh-mdns-address-lookup/0.6.1)
from the n0 team under Apache-2.0. Its transport import points here. Module
paths, documentation and formatting changed, and the unused optional serde
derives were removed. No application-level Cargo patch is needed.

The adapter can also stop and start advertising while it runs
(`set_advertise`), by taking its own records out of the transport.

In the parent [mDNS adapter](../mod.rs), PeerDrop registers each listener
and copies the current passive sightings in one turn. Of what a
listener has not read, only the newest event for each peer is kept, so a slow
one still hears who left, and a peer that came and left unread takes no room.
Without the copy, a
peer announced just before registration could stay invisible because the
cache suppresses unchanged announcements. Expired entries and information
seen only during an explicit address lookup stay out of this snapshot.
The tests in `mdns::tests` use synthetic observations and no network.

Run the tests with `cargo test --locked -p peerdrop --lib mdns::swarm`.
When upstream has all seven fixes, switch back to its registry dependencies
and keep the discovery checks in the release matrix.
