# Apps that could get an adapter

Try these three next:

1. **[DashBeam](https://github.com/tonyantony300/dashbeam): run `peerdrop-sendme` against it.** 10.8k
   stars. It says [manual tickets and the sendme command keep working](https://github.com/tonyantony300/dashbeam#paired-devices),
   and it [depends on](https://github.com/tonyantony300/dashbeam/blob/main/src-tauri/Cargo.toml)
   `iroh-blobs` 0.105, as the crate does. The trial may need no new code.
2. **KDE Connect.** It has a [written protocol](https://invent.kde.org/network/kdeconnect-meta/-/blob/master/protocol.md)
   with a version number, and there is an MIT Rust library to try. It is on Linux desktops
   and Android. Moderate work: an adapter has to pair before it sends.
3. **Quick Share.** It reaches the most people, as Android has it built in. Google publishes
   [message definitions](https://github.com/google/nearby/blob/main/sharing/proto/wire_format.proto).
   It is third because the trial still relies on reverse-engineered behaviour and needs a real phone.
   [Warpinator](https://github.com/linuxmint/warpinator) is cheaper and steadier but reaches fewer people.

The order weighs people reached, work and how stable the protocol is. It is a judgement from reading:
nothing here was run. Facts were read on 1 January 2027. Stars are GitHub stars, which are not a count
of users. The rule for adding an app is in [adapter crates](adapter-crates.md#find-a-new-app).

## Already built or on trial

| App | Speaks | Protocol document | Licence | Rust library | Stars, last release | Adapter | Next |
| --- | --- | --- | --- | --- | --- | --- | --- |
| [LocalSend](https://github.com/localsend/localsend) | HTTP(S) on the local network | [Yes, v2.2](https://github.com/localsend/protocol) | Apache-2.0 | Ours | 107.8k, v1.19.1, 2026-12-12 | `peerdrop-localsend` | Built |
| [sendme](https://github.com/n0-computer/sendme) | iroh blobs, ticket | Not checked | Apache-2.0 OR MIT | [iroh-blobs](https://github.com/n0-computer/iroh-blobs) | 1.3k, v0.37.3, 2026-12-11 | `peerdrop-sendme` | Built |
| [Magic Wormhole](https://github.com/magic-wormhole/magic-wormhole) | Code, mailbox server, direct or relayed TCP | [Yes](https://github.com/magic-wormhole/magic-wormhole-protocols) | MIT | [magic-wormhole.rs](https://github.com/magic-wormhole/magic-wormhole.rs) (EUPL-1.2) | 23.2k, release not checked | `peerdrop-wormhole` | Built |
| [AlterSend](https://github.com/denislupookov/altersend) | Hyperswarm (Pear stack) | No | Apache-2.0 | [peeroxide](https://github.com/Rightbracket/peeroxide) for the connection only | 3.0k, v2.2.0, 2027-01-01 | None | Trial, [#561](https://github.com/Today20092/peerdrop/issues/561) |

## Apps that may already work with an adapter

Only a test with the real program proves this.

| App | Why it might work | Licence | Stars, last release | Adapter | Next |
| --- | --- | --- | --- | --- | --- |
| [wormhole-william](https://github.com/psanford/wormhole-william) | Speaks Magic Wormhole | MIT | 1.3k, v1.0.8, 2025-03-30 | `peerdrop-wormhole`, [tested](../protocol/compatibility/wormhole.md#the-rust-crate) | Done |
| [DashBeam](https://github.com/tonyantony300/dashbeam) | Says sendme works with it | AGPL-3.0 | 10.8k, v0.7.4, 2026-12-18 | `peerdrop-sendme`, untested | Trial: first in the list above |
| [Rymdport](https://github.com/Jacalz/rymdport) | Says it [speaks Magic Wormhole](https://github.com/Jacalz/rymdport#readme) | GPL-3.0 | 1.3k, v3.9.1, 2025-08-11 | `peerdrop-wormhole`, untested | Trial: cheap |
| [nekodrop](https://github.com/zheznanohana/nekodrop) | Says it has LocalSend v2, as experimental | Not checked | 6.6k, release not checked | `peerdrop-localsend`, untested | Wait: its LocalSend part is experimental |

## Other apps

"Reverse-engineered" means others worked out how an app behaves by studying it.

| App | Speaks | Protocol document | Licence | Rust library | Stars, last release | Next, and why |
| --- | --- | --- | --- | --- | --- | --- |
| [KDE Connect](https://invent.kde.org/network/kdeconnect-kde) ([Android](https://github.com/KDE/kdeconnect-android), [GSConnect](https://github.com/GSConnect/gnome-shell-extension-gsconnect)) | UDP discovery, TLS over TCP, pairing | [Yes, version 8](https://invent.kde.org/network/kdeconnect-meta/-/blob/master/protocol.md) | GPL (Android: GPL-2.0) | [kdeconnect-proto](https://codeberg.org/nifou/kdeconnect-rs) 0.2.1, MIT; not tried | Desktop mirror 4.3k, tag v26.12.0 | Trial: written protocol |
| Quick Share: [NearDrop](https://github.com/grishka/NearDrop), [rquickshare](https://github.com/Martichou/rquickshare), [Packet](https://github.com/nozwock/packet) and Android itself | On a shared network, mDNS and TCP with Bluetooth for discovery | Google's message definitions above and [NearDrop's reverse-engineered notes](https://github.com/grishka/NearDrop/blob/master/PROTOCOL.md) | NearDrop Unlicense; rquickshare and Packet GPL-3.0 | rquickshare's `rqs_lib` is [in its repository](https://github.com/Martichou/rquickshare/tree/master/core_lib); its GPL rules it out for our crates | NearDrop 6.4k, v2.2.2, 2026-09-19; rquickshare 3.7k, v0.11.5, 2025-02-23; Packet 1.2k, 0.7.3, 2026-10-02 | Trial: most people reached |
| [Warpinator](https://github.com/linuxmint/warpinator) ([Android, unofficial](https://github.com/slowscript/warpinator-android)) | gRPC on the local network, group code | No prose; the [`.proto` file](https://github.com/linuxmint/warpinator/blob/master/src/warp.proto) only adds to itself | GPL-3.0 | None found | 1.6k, master.mint27, 2026-12-14 | Trial later: steady, fewer people |
| [croc](https://github.com/schollz/croc) | Code, relay, direct WireGuard (Tailscale) streams | None found for live transfers | MIT | None found | 41.3k, v11.7.5, 2026-12-21 | Wait: no document, and it changes fast. A Rust app cannot bundle its Go code as a crate; a [helper program](local-adapters.md) can run it |
| [PairDrop](https://github.com/schlagmichdoch/PairDrop) | Browser WebRTC with its own signalling server | [Overview only](https://github.com/schlagmichdoch/PairDrop/blob/master/docs/technical-documentation.md) | GPL-3.0 | None found | 12.2k, v1.11.5, 2026-12-21 | Wait: needs WebRTC and somebody's server, and the messages must be read from its code |
| [Snapdrop](https://github.com/SnapDrop/snapdrop) | As PairDrop, which grew from it | None found | GPL-3.0 | None found | 19.7k, no GitHub release, last push 2025-02-10 | Skip: quiet |
| [ShareDrop](https://github.com/ShareDropio/sharedrop) | Browser WebRTC | Not checked | MIT | Not checked | 10.8k, release not checked, last push 2025-02-10 | Skip: quiet |
| AirDrop: [OpenDrop](https://github.com/seemoo-lab/opendrop), [owly](https://github.com/t4t5/owly) | Apple Wireless Direct Link, then HTTPS | Reverse-engineered, code and papers | OpenDrop GPL-3.0; owly MIT | [owly-airdrop](https://crates.io/crates/owly-airdrop), not tried | OpenDrop 10.0k, v0.13.0, 2021-04-29; owly 3.6k, release not checked | Wait: needs Linux or macOS control of the Wi-Fi card, which an adapter crate cannot give a phone or Windows app |
| [Flying Carpet](https://github.com/spieglt/FlyingCarpet) | Own TCP protocol, Noise, own hotspot or a shared network | Design notes, not a wire specification | GPL-3.0 | Written in Rust; not checked as a library | 5.4k, v10.0.0, 2026-07-26 | Wait: version 10 [broke version 9](https://github.com/spieglt/FlyingCarpet#readme) |
| [Syncthing](https://github.com/syncthing/syncthing) | Block Exchange Protocol | [Yes](https://docs.syncthing.net/specs/bep-v1.html) | MPL-2.0 | [rbep](https://codeberg.org/Gor-Madatyan/rbep), not tried | 92.4k, v2.2.0, 2026-12-08 | Skip: it keeps folders in step, it does not deliver a file once |
| [qrcp](https://github.com/claudiodangelis/qrcp) | Plain web page for a phone's browser | Not checked | MIT | Not checked | 10.6k, v0.12.0, 2026-11-21 | Skip: needs no adapter; see [#484](https://github.com/Today20092/peerdrop/issues/484) |
| [OnionShare](https://github.com/onionshare/onionshare) | Web page over Tor | Not checked | Not checked | Not checked | 7.4k, v2.7.3, 2026-11-23 | Skip: needs Tor |
| [AirDash](https://github.com/simonbengtsson/airdash) | WebRTC | Not checked | MIT | Not checked | 0.7k, v3.0.0, 2026-12-20 | Skip: few people |

[blood-p2p](https://github.com/anomalyco/blood-p2p) is a connection library in Blood, not a file app, so
it has no row.

## What was not checked

- No app was installed or run.
- The search was GitHub's most-starred file-transfer, file-sharing, AirDrop and Quick Share topics, a
  few name searches and crates.io. Apps that live elsewhere may be missing.
- Server-upload and web file-server projects are left out.
- "None found" means not found in that search. It does not mean that none exists.
