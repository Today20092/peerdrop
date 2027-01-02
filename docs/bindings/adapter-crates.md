# Write or use an adapter crate

An adapter crate lets a Rust app exchange files with a program that does not speak PeerDrop, as
decided in [ADR 0005](../adr/0005-rust-adapter-crates.md). An app that already sends and receives
with PeerDrop reuses its sources, destinations, cancel button and progress display.

| Crate | What it does | Add it | Tested with the real program |
| --- | --- | --- | --- |
| [`peerdrop-sendme`](../../crates/peerdrop-sendme/README.md) | Sends to and receives from sendme as of 0.1.1 | `cargo add peerdrop-sendme` | [Between two Windows computers](../protocol/compatibility/bridges.md#the-sendme-crate-and-the-command) |
| [`peerdrop-wormhole`](../../crates/peerdrop-wormhole/README.md) | Sends to and receives from Magic Wormhole programs | `cargo add peerdrop-wormhole` | [On one Windows computer](../protocol/compatibility/wormhole.md#the-rust-crate) |
| [`peerdrop-localsend`](../../crates/peerdrop-localsend/README.md) | Sends to and receives from LocalSend | `cargo add peerdrop-localsend` | [Its command line program, on one Windows computer](../protocol/compatibility/bridges.md#the-localsend-crate-and-the-command) |

`peerdrop-sendme` needs `peerdrop` 0.3.3 or a later 0.3 version, `peerdrop-localsend` 0.3.2 and `peerdrop-wormhole` 0.3.1. No person outside the project has reviewed their security.

| The app gives | Type | The adapter |
| --- | --- | --- |
| What to send | `Vec<Outgoing>` | Reads each file with `Source::open`. Before it contacts anybody it refuses an item it cannot carry, such as one of unknown size. Stops if a file is longer or shorter than it said, or misses its `blake3` |
| Where to save | `Accepted`, from the app's answer to an offer | Keeps the chosen items with `Accepted::select` and calls `Destination::prepare` once with all of them before it tells the other side yes. Then `open` from 0, `write`, and `commit(Intent::default())` or `discard` for each |
| The stop button | `Cancel` | Stops within a bounded time, tells the other program if its protocol can, and discards unfinished files |
| Progress | `Events` | Emits `Offered`, `Accepted`, `Path`, `Progress` and `AllSent` where they are true |
| Its identity, as bytes | The adapter's own `Identity` type | Makes one and reads it back. The app stores it with its other secrets |

An offer, its report and its errors are the adapter's own types, with `SendEnd` and `ItemResult` for
each item: PeerDrop's own reports describe a native delivery. For a `Folder`, an app names each
receive with a fresh `token::new_id()`, as nothing resumes.

## Find a new app

When somebody finds an open-source app that sends files directly with its own protocol, check the
[candidate list](adapter-candidates.md), add the app, and file a ticket for a trial under
[#164](https://github.com/Today20092/peerdrop/issues/164). Try the unmodified app first, and build the
crate only if the trial works. An adapter stays a separate optional crate and claims only what the
foreign protocol proves.

## Rules

1. **Claim only what the protocol proves.** Report each file, also when only some arrived. A send ends at most as `SendEnd::Received`: no foreign
   acknowledgement is a PeerDrop `Saved`. When every byte went out and no answer came, it is
   `Unconfirmed`.
2. **Ask first.** Nothing is accepted before the app's `Host` said yes, and nothing listens,
   announces or connects before the app started it. Stopping it ends the listener, the open
   connections and a transfer that is running.
3. **Trust no name, size or count** from the other side. Check each path with `peerdrop::path`, bound
   every list, message and wait, and stop at the size that was offered.
4. **Say who it is.** Give the app the other side's identity only as proven, and mark one that is
   merely claimed. A PeerDrop pairing or token means nothing here.
5. **Say which way the bytes go.** An app that allows only direct routes can turn a relay off. The
   adapter then neither offers a relay nor uses one that the other side names, and fails instead. A
   server that a link names is used only after the app allowed it. Never go from HTTPS to HTTP.
6. **End a receive once.** Wait for writes and commits that began, discard what is unfinished, call
   `discard_partials`, then `finish`. An error from `finish` outranks every file that looked saved.
   What was saved here stays saved when the other side never hears it.
7. **Names that come after the yes go through staging.** A Wormhole folder names its files inside its
   archive, after consent. The app gives a private staging folder with a limit in bytes and in files.
   The adapter unpacks there, checks the whole archive, then calls `prepare` once with the real names
   and publishes. It says beforehand that both copies need room, and leaves nothing in staging.
   A destination that is private itself, such as an app's store, may take the files directly by their
   numbers instead, so they need room once: it hears the names in that one `prepare`, and shows
   nothing before the receive has ended. Then it keeps only the files reported as arrived.
   KDE Connect names each file only when its turn comes, with the number and size of all beforehand.
   Its adapter needs no staging: it checks each name, tells the app, and calls `prepare` for that
   file alone before it fetches it. The yes ends at the number and the size that were shown.
8. **Keep secrets out of errors and logs:** codes, tickets, tokens, file names and addresses.
9. **Leave out what the crate does not support** in its own documentation: protocol versions,
   platforms (none of them builds for a browser) and directions.

Test a crate with both sides on loopback, against bad input, and against a pinned release of the real
program ([evidence](../protocol/compatibility/bridges.md)). A test of the crate against itself does
not show that it works with that program.
