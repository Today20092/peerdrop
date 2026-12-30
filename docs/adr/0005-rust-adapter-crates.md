# An app bundles a foreign protocol as a Rust crate beside the library

**Accepted for implementation on 2026-12-29** (owner: what Waft needs from a transfer is built here
first, then adopted there). [Helper programs](../bindings/local-adapters.md) (#200) let a desktop
user add a protocol to an app that is already built. A phone does not let an app start one, and an
app that ships LocalSend, Magic Wormhole or sendme support wants it in its own binary. So each
protocol gets an optional crate in this workspace: `peerdrop-localsend`, `peerdrop-wormhole` and
`peerdrop-sendme`.

An adapter crate depends on `peerdrop`, never the other way round, and adds nothing to the build of
an app that leaves it out. It speaks its own protocol only: it never opens a native session, and a
native session never falls back to it. It takes the app's existing [sources and
destinations](../bindings/storage.md), so files are read, checked for room, named, marked and
published by the code that native transfers use. [The rules for an adapter
crate](../bindings/adapter-crates.md) say what it may claim about a delivery.

## Considered options

- Helper programs only: no phone support, and each app would ship a second executable.
- Features of the `peerdrop` crate: their servers and cryptography would share its version and its
  security surface.
- Leave the code in Waft: other apps could not use it.

## Consequences

- Waft's LocalSend and Magic Wormhole code moves here. It has the same author and licence
  (MIT OR Apache-2.0), was written from the protocol documents and copies neither program.
- Each crate has its own version and release, after the library it needs. Only the owner publishes.
- An app keeps what is its own: consent, which device to show, whether discovery runs, where the
  adapter's identity is stored, and its History.
