# How an extension becomes part of PeerDrop

An extension starts as an experiment. It becomes part of the stable protocol when it has measurements, a second implementation and tests with bad input. [§4.4 of the specification](protocol/peerdrop-v2.md#44-fail-closed-and-experiments) has the rules for its messages.

## Start an experiment

1. Open an [extension proposal](https://github.com/Today20092/peerdrop/issues/new?template=extension.yml). Say what people cannot do today, and why the [capabilities that exist](protocol/peerdrop-v2.md#43-capabilities) do not solve it.
2. [Choose an app name](#choose-an-app-name). The names in [§11 of the specification](protocol/peerdrop-v2.md#11-extensions-outside-v20) are taken.
3. Keep it off until a person turns it on. An app may do so for everybody who uses it, [under three conditions](protocol/peerdrop-v2.md#11-extensions-outside-v20).
4. Make sure that a peer without it works as before.

You need no permission to try an experiment in your own program.

## Add to a value that is closed

Older peers ignore unknown fields and capability names. Add a code without negotiation only if its fallback preserves the meaning for those peers. For example, older peers read a new `status` in `complete` as `"failed"` (§6.8), so a new success code needs a capability that both peers list.

The values below are closed. A malformed control message ends the connection on stream 0 and only the affected transfer on any other control stream (§3.3). A bad data header ends the whole connection (§7.1).

| Closed | How to add to it |
| --- | --- |
| A limit above its ceiling ([§4.5](protocol/peerdrop-v2.md#45-limits)) | A new optional limit under a new name. A peer without it ignores the name and uses the old limit |
| A fifth `route_policy` (§5) | A new capability. Without it, the peer stops before it sends files (§4.4) |
| Another `phase` of a whole transfer (§6.6) | A new capability, or a new optional field beside a valid message |
| Another message `type` (§3.3), or another `mode` or `flags` of a data stream (§7.1) | A new capability |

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
- [ ] **A security review**, if it adds cryptography or a new way to get access. Several AI models from different companies review it, each on its own, and the result is public, as in [the review of 27 December 2026](audits/2026-12-27-ai-security-reviews.md). It happens once, just before the experiment turns on by default, and again only when that code changes. No experiment waits for a person from outside the project: the project cannot pay one. [Anybody may review it](../CONTRIBUTING.md#review-the-security), and such a review counts too.

Then it gets a name without `x-`. The stable version is a new capability: a peer does not treat the `x-` name as the same thing. A new capability is always optional for peers that exist already.

A maintainer decides, and writes the reason in the pull request. "Not now" is a possible answer, also when every box is ticked, because each capability costs every implementer time.

## Retire it

An experiment that nobody will finish, or that a stable capability replaced, is retired:

1. Move its name to `retired` in [the list](protocol/fixtures/experiments-v2.json), and keep it in `reserved`. Nobody may use the name for something else.
2. Say in the table below what to use now.
3. Peers stop listing it. A peer without it already works as before, so no transfer breaks.

A stable capability cannot be taken out of version 2. A later version of this document may advise against it, and version 3 may leave it out ([versions](versioning.md#the-protocol)).

## Decisions

| Date | Experiment | Decision | Why |
| --- | --- | --- | --- |
| 2026-12-13 | The names of [§11.1](protocol/peerdrop-v2.md#111-reserved-experiments) | Reserved outside v2.0 | Version 2.0 needs none of them |
| 2026-12-15 | `x-compress-zstd` | Built, off by default | [Faster on a slow link, slower on a fast one](benchmarks/compression.md#decision) |
| 2026-12-15 | `x-content-reuse` | No message on the wire. [§9.6](protocol/peerdrop-v2.md#96-reusing-what-a-peer-sent-before) works with those that exist | [What a hint would save](benchmarks/content-reuse.md) is not measured on a real network |
| 2026-12-15 | `x-preview`, `x-exec-mode`, `x-symlink` | Built, off by default | No independent second implementation yet |
| 2026-12-16 | An app's own names | Allowed without a review | They carry the app's messages, not files ([§11.7](protocol/peerdrop-v2.md#117-an-apps-own-experiments)) |
| 2026-12-19 | `x-relay-list` | Built, off by default | The signing has no outside review |
| 2026-12-24 | `x-small-batch` | Built, off by default | [On one PC the disk is most of the time](benchmarks/many.md#decision) |
| 2026-12-24 | `x-striped`, `x-webrtc` | Drafts, not built | Both need measurements on real networks first |
| 2026-12-27 | `x-text-intent` | Built, off by default | No app has the buttons yet |
| 2026-12-27 | [`lan-tcp` and `lan-quic`](protocol/extensions/lan-bindings.md) | Built, off by default | Other ways to connect, for programs without iroh. No outside review yet |
| 2026-12-31 | [`lan-quic` and `lan-tcp`](protocol/extensions/lan-bindings.md#10-recommendation) | Recommendation only; both stay off by default. `lan-quic`: recommend go opt-in, defer default. `lan-tcp`: recommend go opt-in UDP-blocked fallback only, defer general default | Cost, 2% loss head-of-line delay (~9× small-file / ~12.5× control slowdown on TCP) and clean non-Rust baseline measured; AI security review (#169) and Windows VPN listener check (#335) remain open |
| 2026-12-27 | [`rtc`](protocol/extensions/rtc-binding.md) | Built, off by default | A browser reaches the other device without a relay. No outside review and no NAT yet |
| 2026-12-27 | [`x-peerdrop-hold`](protocol/extensions/x-peerdrop-hold.md) | Experiment, off by default | Try a chosen device when sender and recipient never overlap. Defer providers under [ADR 0003](adr/0003-offline-delivery.md). |
| 2026-12-27 | Every experiment with cryptography or a new way to get access | AI models do the security review before promotion. No reviewer from outside the project is required | The project cannot pay a reviewer. Anybody may review it ([#169](https://github.com/Today20092/peerdrop/issues/169)) |
| 2026-12-31 | [Receive grants](protocol/extensions/receive-grants.md): a chosen paired device leaves files without a question | Build it, off by default. A record of the receiver, with no message and no `x-` name | The review of pairing (#169) and a separate review of grants both come before it is on by default or called safe |
| 2026-12-31 | [`x-rendezvous`](protocol/peerdrop-v2.md#1112-meeting-by-code-across-networks-x-rendezvous) | Built in part, off by default | Codes that work across networks, held by volunteers. No outside review yet (#187) |

None is promoted and none is retired. Add a row with the pull request that decides.

## Where the experiments are now

| Experiment | State | What is missing |
| --- | --- | --- |
| [`x-peerdrop-hold`](protocol/extensions/x-peerdrop-hold.md) | The [signed statements, permissions, reservations, sealing, encrypted hand-off, pickup, standby and several copies of one file](protocol/peerdrop-v2.md#1111-holding-on-a-chosen-device-x-peerdrop-hold) are built in Rust behind `unstable-hold` and in Python. Separate from Waft's `x-hold` | [The last slice](protocol/extensions/x-peerdrop-hold.md#build-it-in-slices), a security review of the signing and the sealing, and interrupted large-file trials |
| `x-short-code`, `x-pake-pair` | Built in Rust and Python, off by default | The last security review of the cryptography ([evidence index](protocol/pairing-review-index.md)) |
| `x-content-reuse` | Not needed on the wire for local probing: [§9.6](protocol/peerdrop-v2.md#96-reusing-what-a-peer-sent-before) reuses a copy with the messages that exist (built in the Rust library, off by default; [results](benchmarks/content-reuse.md)). Draft 1-RTT top-tree hint RFC: [`extensions/x-content-reuse.md`](protocol/extensions/x-content-reuse.md) | A measurement on real networks (#34) that a 1-RTT top-tree hint pays off, plus both implementations and bad-input vectors |
| `x-exec-mode`, `x-symlink` | Built in Rust and Python, off by default, applied only on Unix ([§11.4](protocol/peerdrop-v2.md#114-metadata-x-exec-mode-and-x-symlink)). To a peer without `x-exec-mode` a file goes without the bit, and the sender hears so; a link stops the send. Both peers apply them to what others send and to what they fetch; in Rust the app says so with `Session::applying`. The command has `--experimental-exec` for the bit alone ([how](commands.md#keep-the-execute-bit-of-a-script-experiment)). The command excludes it when sending or serving by spoken code. Held files, version 1 and the adapters carry no bit. A Python peer lists `x-symlink` only where `os.symlink` takes `dir_fd` | A real transfer between Linux and macOS, and an independent second implementation |
| `x-compress-zstd` | Rust and Python 3.14 or later, off by default. The CLI has [experimental flags](commands.md#send-fewer-bytes). [Direct LAN measurements](benchmarks/transfer-performance.md) include Rust to Python | Further measurements on WAN, relays and a weak device (#34), including CPU and incompressible files |
| `x-preview` | Built in Rust and Python, off by default ([§11.5](protocol/peerdrop-v2.md#115-previews-x-preview)). A preview is the file itself, so only pictures up to 40 KiB have one | Measurements, an independent second implementation, the command line, and thumbnails of larger pictures |
| `x-relay-list` | The list of volunteer relays ([§11.8](protocol/peerdrop-v2.md#118-volunteer-relays-x-relay-list)). Rust and Python read, check, merge and write it. `peerdrop relay run --announce` serves it, and a device with `--experimental-volunteer-relays` fetches it and uses relays from it | The last security review of the signing and the merge, a whole transfer between two networks through a relay found in the list (#108), and measurements with more than one relay (#109) |
| `x-rendezvous` | Spoken codes across networks ([§11.12](protocol/peerdrop-v2.md#1112-meeting-by-code-across-networks-x-rendezvous)). `peerdrop relay run --announce --rendezvous` holds the hints, and the Python peer shows and finds a code there. The Rust library does both behind `unstable-rendezvous`. A group can use a [directory of its own](protocol/peerdrop-v2.md#a-directory-of-one-group) in place of volunteers, with `peerdrop relay run --rendezvous-access FILE`. A node started with `NodeOptions::meeting` reaches a relay in a hint only at its [checked addresses](protocol/extensions/rendezvous-review.md) | A client in the command, a meeting between two networks, and the security review |
| `x-small-batch` | Wire format specified in [§11.9](protocol/peerdrop-v2.md#119-small-file-batching-x-small-batch) with vectors in [`small-batch-v2.json`](protocol/fixtures/small-batch-v2.json), built in Rust and Python with bidirectional cross-peer interop tests, off by default | Many-small-file measurements on real networks (#34) before promotion |
| `x-text-intent` | A hint for a button beside a saved text: show, copy or open link ([§11.10](protocol/peerdrop-v2.md#1110-what-to-do-with-a-saved-text-x-text-intent)). Built in the Rust library and in Python, off by default, with no switch in the command. A Rust peer gives an app the hint when it receives a push, not when it fetches. The app shows the button | An app with the buttons, tried by people, and an independent second implementation |
| `x-striped` | Draft RFC: [`extensions/x-striped.md`](protocol/extensions/x-striped.md) (multi-stream striped Mode 3 transfer for unhashed large files) | Schema, bad-input vectors, Rust and Python implementations, and high-BDP WAN measurements (#34) |
| `x-webrtc` | Draft RFC: [`extensions/x-webrtc.md`](protocol/extensions/x-webrtc.md) (direct WebRTC DataChannel upgrade signaled over `/peerdrop/2`) | The security review of the DTLS-to-Ed25519 binding, schema and vectors, browser + native implementations, and LAN/WAN/NAT measurements (#34; see [browser transport limits](benchmarks/browser-direct.md)) |
| [`lan-tcp` and `lan-quic`](protocol/extensions/lan-bindings.md), transports and not capabilities | Both are built in the Python peer, which passes every version 2 scenario over them, and in the Rust library behind Cargo features. The two exchange files over each. `x-lan-tcp` and `x-lan-quic` in a link say where a peer listens. A pairing and mDNS carry `x-lan-tcp` too. With `--experimental-lan-tcp` the command falls back to TCP | The last security review of the identity check |
| [`rtc`](protocol/extensions/rtc-binding.md), a transport and not a capability | A plain JavaScript peer in the browser and the Python peer connect over WebRTC with two signed codes. The Python peer passes every version 2 scenario over it | A Rust peer, two real devices, NAT, Safari, and the last security review of the codes |
| [Receive grants](protocol/extensions/receive-grants.md), a record of the receiver and not a capability | The rules and their cases, in short in [§11.13](protocol/peerdrop-v2.md#1113-files-without-a-question-receive-grants). The Rust library (behind `unstable-receive-grants`), Python peer and command (`--experimental-grants`) use the local network by default. A person can choose “from anywhere” for one paired device | The review of pairing and a review of its own |
| An app's own, such as `x-myapp-presence` | Its messages ride a persistent session ([§11.7](protocol/peerdrop-v2.md#117-an-apps-own-experiments)). The Rust library lists what `Host::experiments` names and sends with `Persistent::extension` | Nothing: an app's experiment stays its own |

Nothing has been promoted yet. An experiment does not hold up version 2.0.
