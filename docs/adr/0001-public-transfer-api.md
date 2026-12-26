# Shared transfers belong behind PeerDrop’s public API

Accepted 2026-12-26.

Waft is the reference application and the Rust library is the reference implementation. Build reusable transfer behaviour here first and release it through documented public interfaces so independent applications get the same capabilities. Keep the specification authoritative for native peers and the Python peer independent of the Rust implementation.

## Consequences

- Before implementation, identify an independent consumer and decide whether the change concerns the wire, a reusable SDK operation, an optional compatibility adapter or app policy. Publish the contract and a way to verify it. Link the downstream integration to a released version.
- Apply the specification, schema, fixture, implementation and conformance rules to wire changes. An SDK helper alone does not change the wire. Keep the protocol, library, CLI and kit on their own [version tracks](../versioning.md).
- Expose explicitly selected foreign adapters outside native sessions through the public application interface. A third party may ship an adapter independently. Report the actual protocol, supported routes and delivery evidence. Require a fresh decision to switch protocols.
- Keep trust preferences, device selection, notifications and other product choices in the application. A private experiment can inform a public proposal. Apply [extension review](../extensions.md) before promotion.
- Build and test the SDK and command without Waft. Never depend on Waft crates, private services or a sibling checkout. Verify new behaviour from outside the implementation, including an independent peer for wire changes and a pinned real release for adapter compatibility.
