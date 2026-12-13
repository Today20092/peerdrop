# Vendored swarm-discovery

Copied from the crates.io release `swarm-discovery` 0.6.6 (https://github.com/rkuhn/swarm-discovery), licensed Apache-2.0 (see `LICENSE.Apache_2.0`). Examples, tests and repo tooling were left out. The doctest on `Discoverer` fails to build here, because its `if-addrs` dev-dependency was left out too.

Waft's patches, each marked "Changed by Waft" or "Added by Waft" in the source:

1. `src/receiver.rs`: the receive buffer holds 65,535 bytes instead of 1,472. Windows fails a receive that doesn't fit (error 10040) instead of truncating it, which stopped discovery for good.
2. `src/sender.rs`: the first PTR query goes out 10–30 ms after start instead of after a full `tau` (700–770 ms for `Discoverer::new_interactive`, which iroh's mDNS lookup uses). When our records first become ready, or their TXT attributes change, we announce them unsolicited (RFC 6762 §8.3) after 10–30 ms of jitter. Announcements are debounced (changes while one is scheduled join it) and keep at least 200 ms from the last announcement or answer. Tests: `sender::tests` and the "Added by Waft" tests in `src/lib.rs`.

Run the tests with `cargo test --lib --manifest-path vendor/swarm-discovery/Cargo.toml`, and delete the `Cargo.lock` that this writes. CI doesn't run them, since `vendor` is outside the workspace.

Drop each patch once upstream has it; drop this copy once none is left. Patch 2 is written up for upstream in the description of the Waft PR that closes issue #421.
