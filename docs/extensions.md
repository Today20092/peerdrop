# How an extension becomes part of PeerDrop

An extension starts as an experiment. It becomes part of the stable protocol when it has measurements, a second implementation and tests with bad input. [§4.4 of the specification](protocol/peerdrop-v2.md#44-fail-closed-and-experiments) has the rules for its messages.

## Start an experiment

1. Open an issue. Say what people cannot do today, and why the [capabilities that exist](protocol/peerdrop-v2.md#43-capabilities) do not solve it.
2. [Choose an app name](#choose-an-app-name). The names in [§11 of the specification](protocol/peerdrop-v2.md#11-extensions-outside-v20) are taken.
3. Keep it off until a person turns it on.
4. Make sure that a peer without it works as before.

You need no permission to try an experiment in your own program.

## Choose an app name

Start with `x-` and your app name. Use 3 to 64 ASCII characters in all, with lowercase
letters, digits, underscores and hyphens only. Both `x-myapp-presence` and `x-app_sync-2`
are valid. A breaking revision gets another name such as `x-myapp-presence-2`. Offer
both names only if you still speak both versions. Never silently reinterpret a message.

Check the [version 1 list](protocol/fixtures/experiments-v2.json) in the revision you
build against. The kit can [print it offline](protocol/conformance.md#check-an-app-name).
Every name in `reserved` is taken, including `retired` names. Repeat this check when
you update the kit. No server or registration is needed. If you maintain the list,
keep earlier reservations when a draft ends or a name is promoted. Record obsolete
names in `retired` and keep them in `reserved`. The format version describes this
file. The kit's contract digest identifies its exact contents.

Only use an app message after both sides opt in and list the same name alongside
`multi_transfer` ([§11.7](protocol/peerdrop-v2.md#117-an-apps-own-experiments)).
The Rust library filters an invalid or reserved app name out of both greetings.
The Python reference peer has no private message handler. It can still transfer files
when the remote greeting lists unfamiliar names.

## Promote it

A pull request can promote an experiment when all of these are true:

- [ ] **Measurements.** They compare it with the stable protocol on the same files and network, and anybody can run them again. They show the cost too, such as memory. A feature that is not about speed shows instead what a person can now do.
- [ ] **Two implementations.** Somebody wrote the second one from the text alone, without reading the first. They exchange files in both directions.
- [ ] **Bad input.** The test data has messages that a peer must refuse: wrong, too large, out of order, and sent without the capability. Both implementations refuse them.
- [ ] **The whole contract.** The specification, schema, test data, rules and both implementations change together. The [verification kit](protocol/conformance.md#add-a-check) checks it.
- [ ] **An outside review**, if it adds cryptography or a new way to get access. The reviewer is not one of its authors, and the result is public.

Then it gets a name without `x-`. The stable version is a new capability: a peer does not treat the `x-` name as the same thing. A new capability is always optional for peers that exist already.

A maintainer decides, and writes the reason in the pull request. "Not now" is a possible answer, also when every box is ticked, because each capability costs every implementer time.

## Where the experiments are now

| Experiment | State | What is missing |
| --- | --- | --- |
| `x-short-code`, `x-pake-pair` | Built in Rust and Python, off by default | An outside review of the cryptography ([evidence index](protocol/pairing-review-index.md)) |
| `x-content-reuse` | Not needed on the wire for local probing: [§9.6](protocol/peerdrop-v2.md#96-reusing-what-a-peer-sent-before) reuses a copy with the messages that exist (built in the Rust library, off by default; [results](benchmarks/content-reuse.md)). Draft 1-RTT top-tree hint RFC: [`extensions/x-content-reuse.md`](protocol/extensions/x-content-reuse.md) | A measurement on real networks (#34) that a 1-RTT top-tree hint pays off, plus both implementations and bad-input vectors |
| `x-exec-mode`, `x-symlink` | Built in Rust and Python, off by default, applied only on Unix ([§11.4](protocol/peerdrop-v2.md#114-metadata-x-exec-mode-and-x-symlink)). A Rust peer applies them when it receives a push; when it fetches it lists neither, so it gets no links and no execute bits that way. A Python peer applies them both ways, and lists `x-symlink` only where `os.symlink` takes `dir_fd` | Measurements, an independent second implementation, and the CLI and kit adapters |
| `x-compress-zstd` | Rust and Python 3.14 or later, off by default. The CLI has [experimental flags](commands.md#send-fewer-bytes). [Direct LAN measurements](benchmarks/transfer-performance.md) include Rust to Python | Further measurements on WAN, relays and a weak device (#34), including CPU and incompressible files |
| `x-preview` | Built in Rust and Python, off by default ([§11.5](protocol/peerdrop-v2.md#115-previews-x-preview)). A preview is the file itself, so only pictures up to 40 KiB have one | Measurements, an independent second implementation, the command line, and thumbnails of larger pictures |
| `x-relay-list` | The list of volunteer relays ([§11.8](protocol/peerdrop-v2.md#118-volunteer-relays-x-relay-list)). Rust and Python read, check, merge and write it. `peerdrop relay run --announce` serves it, and a device with `--experimental-volunteer-relays` fetches it and uses relays from it | An outside review of the signing and the merge, a whole transfer between two networks through a relay found in the list (#108), and measurements with more than one relay (#109) |
| `x-small-batch` | Wire format specified in [§11.9](protocol/peerdrop-v2.md#119-small-file-batching-x-small-batch) with vectors in [`small-batch-v2.json`](protocol/fixtures/small-batch-v2.json), built in Rust and Python with bidirectional cross-peer interop tests, off by default | Many-small-file measurements on real networks (#34) before promotion |
| `x-striped` | Draft RFC: [`extensions/x-striped.md`](protocol/extensions/x-striped.md) (multi-stream striped Mode 3 transfer for unhashed large files) | Schema, bad-input vectors, Rust and Python implementations, and high-BDP WAN measurements (#34) |
| `x-webrtc` | Draft RFC: [`extensions/x-webrtc.md`](protocol/extensions/x-webrtc.md) (direct WebRTC DataChannel upgrade signaled over `/peerdrop/2`) | Outside review of DTLS-to-Ed25519 binding, schema and vectors, browser + native implementations, and LAN/WAN/NAT measurements (#34; see [browser transport limits](benchmarks/browser-direct.md)) |
| An app's own, such as `x-myapp-presence` | Its messages ride a persistent session ([§11.7](protocol/peerdrop-v2.md#117-an-apps-own-experiments)). The Rust library lists what `Host::experiments` names and sends with `Persistent::extension` | Nothing: an app's experiment stays its own |

Nothing has been promoted yet. An experiment does not hold up version 2.0.
