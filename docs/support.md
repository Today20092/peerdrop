# What version 2.0 supports

See the [release checks](benchmarks/release-verification.md#version-20-checks) for the revisions, platforms and test results behind this list. Each archive has a SHA-256 checksum. Choose a [download for your system](https://github.com/Today20092/peerdrop/releases/latest) and check that `peerdrop --version` reports 0.3.0 or later.

On Windows and Linux, both the Rust command and the Python peer passed all 927 checks at [`e8623c69`](https://github.com/Today20092/peerdrop/commit/e8623c69f9483badda0ea9615fd3a1f80e115e1a) before the freeze. The [published reports](protocol/compatibility/dashboard.md) identify each tested build and the exact contract it ran against.

## Systems

| System | Command and Rust library | Proof |
| --- | --- | --- |
| Windows 11, x86-64 | Supported | [Windows checks](benchmarks/release-verification.md#version-20-checks) and [transfers to another computer](benchmarks/real-network.md) |
| Linux, x86-64 | Supported | [Linux checks](benchmarks/release-verification.md#version-20-checks) and [transfers to another computer](benchmarks/real-network.md) |
| Linux, arm64 | Archive only | [The package workflow](../.github/workflows/package.yml) builds the archive and tries it |
| macOS, Apple silicon | Supported | [Hosted checks and trials on a MacBook Pro](benchmarks/release-verification.md) |
| macOS, Intel | Archive only | The package workflow builds the archive and tries it |
| Android | Library tested inside an app, and the command by itself, on one phone. No standalone app and no archive | Galaxy S25 Ultra on [18 December](benchmarks/android.md), [27 December on mobile data](benchmarks/real-network.md#a-phone-on-mobile-data) and 30 December with the command: [over a VPN](https://github.com/Today20092/peerdrop/issues/277#issuecomment-8233566676), then [on Wi-Fi and on mobile data](https://github.com/Today20092/peerdrop/issues/277#issuecomment-8234477111). All runs used builds from before 0.3.2 |
| iPhone and iPad | **Not supported** | Nobody has tried it |

## Browsers

The [web page](../interop/web/README.md) always needs a relay.

| Browser | State | Proof |
| --- | --- | --- |
| Chromium | Works with limits | [Browser checks](benchmarks/release-verification.md#version-20-checks) passed where supported. Some features are missing and some rules still need a manual check |
| Firefox | Tested, outside the support list | [Storage and download checks](benchmarks/release-verification.md#version-20-checks) and [transfers with the Rust library](protocol/compatibility/pairs.md#native-rust-library-and-browser) |
| Safari | **Not supported** | [Windows WebKit tests](benchmarks/release-verification.md#windows-webkit-receipts-28-december-2026) do not test Safari |

## Other peers

| Peer | State |
| --- | --- |
| Python peer | Independent implementation with an experimental interface. See [the automated checks](protocol/compatibility/peerdrop-py.json) and the [checks that need a person](protocol/compatibility/README.md#what-only-a-person-can-check) |
| Client built from the specification alone | Archived trial. Three checks still fail across the [sender](protocol/compatibility/clean-room-sender.json) and [receiver](protocol/compatibility/clean-room-receiver.json). [A corrected copy](protocol/compatibility/README.md#progress-in-the-archived-client) passed separately |
| Programs that speak version 1 | Go on working. Version 1 is frozen |

## Other protocols

| App | State |
| --- | --- |
| LocalSend | `peerdrop localsend`, from 0.3.2 on, and the [`peerdrop-localsend`](https://crates.io/crates/peerdrop-localsend) crate 0.1.1. Tested with the LocalSend 1.19.1 command line program on one Windows PC. The phone and desktop apps, and a PIN there, are not tested yet. [What was checked](protocol/compatibility/bridges.md#the-localsend-crate-and-the-command) |
| sendme | `peerdrop sendme`, from 0.3.2 on, receives. From 0.3.3 on it also sends. Rust apps can send and receive with [`peerdrop-sendme` 0.1.2](https://crates.io/crates/peerdrop-sendme/0.1.2). Version 0.1.0 receives only. Tested with sendme 0.37.3 between two Windows PCs that connected directly. [What was checked](protocol/compatibility/bridges.md#the-sendme-crate-and-the-command) |
| Magic Wormhole | `peerdrop wormhole`, from 0.3.2 on. The [`peerdrop-wormhole`](https://crates.io/crates/peerdrop-wormhole) crate 0.1.1 sends to it and receives from it. Tested with two of its programs on one Windows PC. [What was checked](protocol/compatibility/wormhole.md#the-rust-crate) |

## Not part of 2.0

- **Experiments.** Every `x-` capability, `lan-tcp`, `lan-quic` and `rtc` are off unless somebody turns them on. A test in the Rust library and one in the Python peer check that no `hello` lists one by default. [Where each one is](extensions.md#where-the-experiments-are-now).
- **Spoken codes and pairing.** Off by default, like every experiment with cryptography or a new way to get access, until several AI models from different companies have reviewed it. No person outside the project has reviewed their cryptography.

## Not tested

These need more devices. Version 2.0 does not wait for them, and [#277](https://github.com/Today20092/peerdrop/issues/277) keeps the list.

- Two Android phones with each other: pairing, discovery, offline transfer and recovery.
- A phone hotspot with no router.
- The exact release version on a phone. The last run used [`40051f67`](https://github.com/Today20092/peerdrop/commit/40051f67), two changes before 0.3.2.
- A fair speed comparison of direct Wi-Fi and a VPN. Both work, but the only times come from a busy computer.
- The speed and memory of Waft before and after its move to version 2.

## Known limits

- The Python peer's experimental `lan-quic` binding kept one UDP socket open per outgoing connection across 12 transfers on Linux. Leave it off for long-running processes. [LAN transport work](https://github.com/Today20092/peerdrop/issues/165).
- No person outside the project has reviewed the security of PeerDrop. [What two AI models read](audits/2026-12-27-ai-security-reviews.md).
- `local_only` has not been captured on real hardware while a computer changes its network, on Linux and macOS. [Details](protocol/local-only-platforms.md).
- **`direct_only` can fail across networks.** It failed 6 of 6 times between a phone on mobile data and a home network, where the default found a direct way each time. Use it on one network, or where a peer has a public address.
- Only one phone was tested over mobile data. [What was measured](benchmarks/real-network.md).
- After a `send` or `fetch` is killed, an immediate `retry` waits about 4 seconds, until the other side is sure that the old program is gone. Over a very slow connection it takes longer. It then goes on from what arrived. If the other side runs version 0.3.1 or older, the wait is about 30 seconds.
- When a device changes networks in the middle of a transfer, the sender can wait about 50 seconds longer for the answer although the file is there. With a shorter `--timeout` it ends as `unconfirmed`: run `peerdrop check ID` before sending again. [#377](https://github.com/Today20092/peerdrop/issues/377).
- **A VPN that also routes your local network** (such as Tailscale with a route to that network) can keep a device from answering others nearby. If that device opens a pairing or runs `serve`, the other device may get `timeout` from `pair join` or `send`. In versions after 0.3.3, `pair open` warns with `vpn_takes_over` when it detects this. `serve` does not warn. Turn the VPN off, or on Linux and Android restart `pair open` or `serve` with `--route-policy local_only`. On macOS the VPN can still take replies with that option. For pairing alone, you can also open it on the other device. [#615](https://github.com/Today20092/peerdrop/issues/615).
- A `local_only` transfer with an Android phone whose VPN also routes the local network works from the version after 0.3.3 on ([#358](https://github.com/Today20092/peerdrop/issues/358)). Up to 0.3.3, turn the VPN off for it.
- **exFAT on Windows**, as on many memory cards and USB sticks, works from 0.3.3 on. Older versions can neither send from such a drive nor save to it. Two things differ from NTFS, because exFAT has no place for them: a received file gets no mark that it came from the internet, so Windows does not warn before you open it. And the notes that `--experimental-reuse` keeps have no private permissions: whoever can read the drive can read them. FAT32 and network drives are not tested. [#383](https://github.com/Today20092/peerdrop/issues/383).
- One transfer holds at most 250,000 items, and then needs about 500 MiB of memory.
