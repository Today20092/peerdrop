<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="brand/svg/wordmark-reverse.svg">
    <img src="brand/svg/wordmark-color.svg" width="356" height="70" alt="PeerDrop">
  </picture>
</h1>

<p align="center"><strong>Send files and folders between apps and devices, no account needed. An open, encrypted peer-to-peer protocol.</strong></p>

<p align="center">
  <a href="https://github.com/Today20092/peerdrop/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/Today20092/peerdrop?include_prereleases&amp;style=for-the-badge&amp;label=Release&amp;color=B3CBFF&amp;labelColor=111827"></a>
  <a href="docs/protocol/peerdrop-v2.md"><img alt="Protocol version 2.0" src="https://img.shields.io/badge/Protocol-v2.0-B3CBFF?style=for-the-badge&amp;labelColor=111827"></a>
  <a href="Cargo.toml"><img alt="Rust 1.92 or later" src="https://img.shields.io/badge/Rust-1.92%2B-B3CBFF?style=for-the-badge&amp;logo=rust&amp;labelColor=111827"></a>
  <a href="#licence"><img alt="License: MIT or Apache 2.0" src="https://img.shields.io/badge/License-MIT%20or%20Apache--2.0-DCE6FF?style=for-the-badge&amp;labelColor=111827"></a>
</p>

<p align="center">
  <a href="#send-a-file"><b>Install</b></a> ·
  <a href="docs/commands.md">Commands</a> ·
  <a href="crates/peerdrop">Rust library</a> ·
  <a href="interop/python">Python example</a> ·
  <a href="docs/protocol/peerdrop-v2.md">Specification</a> ·
  <a href="docs/README.md">All documents</a>
</p>

PeerDrop gives apps, browsers and AI agents an open protocol for sending files and folders between devices without an account. You choose the route and can resume interrupted transfers. Both peers authenticate their connection over [iroh](https://www.iroh.computer). Files travel encrypted, directly or through a relay. The receiver verifies the contents and reports what it saved. For a browser download, it can only confirm receipt. You don't need to install [Waft](https://github.com/Today20092/waft), the app PeerDrop came from.

## Send a file

Install the command on both computers. The installers use the latest published release. For protocol v2.0, check that `peerdrop --version` reports `0.3.0` or later before switching. On Linux and macOS:

```sh
curl -fsSL https://github.com/Today20092/peerdrop/releases/latest/download/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://github.com/Today20092/peerdrop/releases/latest/download/install.ps1 | iex
```

There are [other ways to install it](docs/commands.md#install-the-command), such as from source.

On the computer that receives, start the server and leave it running:

```sh
peerdrop serve
```

In a second terminal there, create a link that allows sending into one folder for a day:

```sh
peerdrop token create --into ./inbox --expires 24h --link-file inbox.secret
```

`inbox.secret` works like a password for that folder. Move it to the other computer over a private channel, then send:

```sh
peerdrop send ./report.pdf ./photos --to inbox.secret
```

The reply says `"state": "arrived"` once the receiver has checked and saved every file. [All commands](docs/commands.md) covers sharing files for others to fetch, and use by AI agents.

## Build with it

| You want to | Start here |
| --- | --- |
| Try it on one computer first, by hand or with an agent | [First verified transfer](docs/protocol/minimal-v2.md): move a file, put a peer into an app, or write your own peer |
| Add transfers to a Rust program | [Rust library](crates/peerdrop) |
| Choose a desktop, mobile or browser integration | [Platform guide and transport limits](docs/bindings.md) |
| Use it from a script or an agent | [`peerdrop` command](crates/peerdrop-cli) |
| See it in another language | [Python example](interop/python) |
| Try version 2 in a web page | [Web page](interop/web) |
| Reduce setup time or bytes sent | [Transfer options and measurements](docs/benchmarks/transfer-performance.md) |
| Exchange files with the Waft app | [Connect to Waft](docs/protocol/README.md) |
| Write your own implementation | [Implementation skill](skills/implement-peerdrop/SKILL.md), [v2 specification](docs/protocol/peerdrop-v2.md) and [verification kit](docs/protocol/conformance.md) |

If you write your own, implement one role first. Check its exact messages against the [fixtures](docs/protocol/fixtures), then exchange files with a separate program.

## Give it to an AI agent

Paste this, with your job at the end:

```text
Read https://peerdrop.usewaft.app/llms.txt and take the line that fits my job. Install PeerDrop and its skill if they are missing. Never open or print a .secret file: pass its name to peerdrop. My job:
```

To add both skills to your agent yourself, run `npx skills add Today20092/peerdrop`. The [command skill](crates/peerdrop-cli/skill/SKILL.md) covers transfers and [structured recovery](docs/commands.md#give-it-to-an-ai-agent). The [implementation skill](skills/implement-peerdrop/SKILL.md) covers building version 2 into an app. In this repository, agents start at [llms.txt](llms.txt).

## Version 2

Protocol v2.0 is stable since PeerDrop 0.3.0. That covers the [wire rules](docs/protocol/peerdrop-v2.md), [schema](docs/protocol/schema/peerdrop-v2.schema.json) and [test vectors](docs/protocol/fixtures) for the baseline and seven capabilities. [Experiments](docs/extensions.md) remain optional and may change. The command, Rust library and Python peer speak both versions. The command creates version 2 links by default. Use `--protocol 1` for a [version 1](docs/protocol/peerdrop-v1.md) peer. See [upgrading and rolling back](docs/versioning.md#move-to-version-2), the [work map](docs/roadmap.md) and the [documentation index](docs/README.md).

Before you rely on it:

- **No person outside the project has reviewed the security.** [What was reviewed](SECURITY.md#what-nobody-outside-the-project-has-reviewed).
- **Spoken codes and pairing are off by default** until a last review by several AI models from different companies. Use a link.
- **iPhone and iPad are not supported.** Nobody has tried them. Android has no app of ours, and two Android phones with each other are not tested.

[What version 2.0 supports](docs/support.md) lists every system and browser with its proof.

## Contribute

Run one command from this folder. It checks formatting and lints, runs every Rust and Python test, and sends files between the two over v2. It needs [uv](https://docs.astral.sh/uv/) and [cargo-nextest](https://nexte.st/). GitHub runs the same command on Linux, Windows and macOS.

```sh
uv run --frozen --project interop/python scripts/check.py
```

If you change v1, also run its cross-language test from `interop/python`, with the absolute path to the built command. Allow about 1 GB of temporary space.

```sh
uv run --frozen python live.py --peer PATH
```

A change to the wire format needs the rule, language-neutral fixtures and observable results in both implementations. Keep v1 compatible, or use a separate experimental binding.

| You want to | Read |
| --- | --- |
| Contribute a fix, benchmark, or finishable `repro-only` draft PR | [Contributing guide](CONTRIBUTING.md) and [contributor skill](skills/contribute-peerdrop/SKILL.md) |
| Find the exact proof command for a change | [Verification map](docs/agents/VERIFICATION.md) |
| Report a bug without giving away names or secrets | [Report a bug](docs/report-a-bug.md) |
| Report a security problem in private | [Security](SECURITY.md) |
| Know what may change, and when | [Versions and compatibility](docs/versioning.md) |
| Propose a new feature of the protocol | [Extensions](docs/extensions.md) |
| See which rules each peer was shown to keep | [Compatibility reports](docs/protocol/compatibility/README.md) |

## Support the project

PeerDrop is free and open source. You can [sponsor its development](https://github.com/sponsors/Today20092) on GitHub.

## Origin

PeerDrop was extracted from [Waft at 4cb9b155](https://github.com/Today20092/waft/tree/4cb9b15513525bab3b6cd855eebee9981432426d) under [ADR 0019](https://github.com/Today20092/waft/blob/main/docs/adr/0019-open-transfer-protocol.md). Existing Waft releases remain available there. This project has its own release cycle and its own [brand kit](brand/README.md).

## Licence

Code is available under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). The specifications (versions 1 and 2) and the version 1 conformance fixtures also offer CC0-1.0. The [patched swarm-discovery dependency](crates/peerdrop/src/mdns/swarm/WAFT.md) retains its Apache 2.0 licence.
