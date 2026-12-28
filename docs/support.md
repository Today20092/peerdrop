# What version 2.0 supports

**A draft for the release candidate, 27 December 2026.** Each row names its proof. What has no proof is not a promise. Version 2.0 is not released yet: [what is still open](https://github.com/Today20092/peerdrop/issues/44).

## Systems

| System | Command and Rust library | Proof |
| --- | --- | --- |
| Windows 11, x86-64 | Supported | Every check on each commit to `main`, [the role report](protocol/compatibility/README.md), [transfers to another computer](benchmarks/real-network.md) |
| Linux, x86-64 | Supported | The same checks, on every pull request too, and the same transfers |
| Linux, arm64 | Archive only | [The package workflow](../.github/workflows/package.yml) builds the archive and tries it |
| macOS, Apple silicon | Supported | Every check on each commit to `main`, and [trials on a MacBook Pro](benchmarks/release-verification.md) |
| macOS, Intel | Archive only | The package workflow builds the archive and tries it |
| Android | No app of ours. The library works inside an app | One Galaxy S25 Ultra: [18 December](benchmarks/android.md), and [27 December on mobile data](benchmarks/real-network.md#a-phone-on-mobile-data), both with older builds |
| iPhone and iPad | **Not supported** | Nobody has tried it |

## Browsers

The [web page](../interop/web/README.md) always needs a relay.

| Browser | State | Proof |
| --- | --- | --- |
| Chromium | Works, but its reports are incomplete | No check failed. Some rules can only be checked by hand, or the page has no support for them |
| Firefox | Tried, not supported | A sample of checks on an older build and [a file sent both ways with the Rust library](protocol/compatibility/pairs.md#native-rust-library-and-browser) on Linux and Windows, 28 December |
| Safari | **Not supported** | Nobody has tried it |

## Other peers

| Peer | State |
| --- | --- |
| Python peer | A second opinion on the protocol with no stable interface. It passed all 921 automated checks in the [report for draft `3da505f2179d`](protocol/compatibility/peerdrop-py.json) |
| The client that an agent built from the documents | A trial, not for use. It failed two rules of draft `3da505f2179d`. See the [sender](protocol/compatibility/clean-room-sender.json) and [receiver](protocol/compatibility/clean-room-receiver.json) reports |
| Programs that speak version 1 | Go on working. Version 1 is frozen |

## Not part of 2.0

- **Experiments.** Every `x-` capability, `lan-tcp`, `lan-quic` and `rtc` are off unless somebody turns them on. A test in the Rust library and one in the Python peer check that no `hello` lists one by default. [Where each one is](extensions.md#where-the-experiments-are-now).
- **Spoken codes and pairing.** Off by default, like every experiment with cryptography or a new way to get access, until several AI models from different companies have reviewed it. No person outside the project has reviewed their cryptography.

## Not tested

These need more devices. Version 2.0 does not wait for them, and [#277](https://github.com/Today20092/peerdrop/issues/277) keeps the list.

- Two Android phones with each other: pairing, discovery, offline transfer and recovery.
- A phone hotspot with no router.
- A `fetch` on a phone that is stopped in the middle and then goes on. On a computer it works.
- The exact release version on a phone. Both phone runs used older builds, the last one `4eb09e16` from the branch of [#246](https://github.com/Today20092/peerdrop/pull/246).
- Direct Wi-Fi compared with a VPN, and a desktop and a phone that send at the same time.
- The speed and memory of Waft before and after its move to version 2.

## Known limits

- No person outside the project has reviewed the security of PeerDrop. [What two AI models read](audits/2026-12-27-ai-security-reviews.md).
- `local_only` has not been captured on real hardware while a computer changes its network, on Linux and macOS. [Details](protocol/local-only-platforms.md).
- **`direct_only` can find no way over the internet.** It failed 6 of 6 times between a phone on mobile data and a home network, where the default found a direct way each time. Use it on one network, or where a peer has a public address.
- The internet was crossed by one phone, once. [What was measured](benchmarks/real-network.md).
- After a `send` or `fetch` is killed, a `retry` in the first 30 seconds waits until the other side drops the old connection. It then goes on from what arrived.
- One transfer holds at most 250,000 items, and then needs about 500 MiB of memory.
