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
| Android | No app of ours. The library works inside an app | [One Galaxy S25 Ultra](benchmarks/android.md), 18 December, with an older build |
| iPhone and iPad | **Not supported** | Nobody has tried it |

## Browsers

The [web page](../interop/web/README.md) always needs a relay.

| Browser | State | Proof |
| --- | --- | --- |
| Chromium | Works, but its reports are incomplete | No check failed. Some rules can only be checked by hand, or the page has no support for them |
| Firefox | Tried, not supported | A sample of the checks, on an older build |
| Safari | **Not supported** | Nobody has tried it |

## Other peers

| Peer | State |
| --- | --- |
| Python peer | A second opinion on the protocol. It passes every check, but has no stable interface |
| The client that an agent built from the documents | A trial, not for use. It fails two rules of the current contract |
| Programs that speak version 1 | Go on working. Version 1 is frozen |

## Not part of 2.0

- **Experiments.** Every `x-` capability, `lan-tcp`, `lan-quic` and `rtc` are off unless somebody turns them on. A test in the Rust library and one in the Python peer check that no `hello` lists one by default. [Where each one is](extensions.md#where-the-experiments-are-now).
- **Spoken codes and pairing.** Off by default until a cryptographer outside the project has reviewed them.

## Known limits

- No person outside the project has reviewed the security of PeerDrop. [What two AI models read](audits/2026-12-27-ai-security-reviews.md).
- `local_only` has not been captured on real hardware while a computer changes its network, on Linux and macOS. [Details](protocol/local-only-platforms.md).
- A direct connection over the internet has not been measured. [What was](benchmarks/real-network.md).
- One transfer holds at most 250,000 items, and then needs about 500 MiB of memory.
