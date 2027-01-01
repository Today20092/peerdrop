# Security

See the [threat model](docs/threat-model.md) for who can see a transfer, which files to keep private and what the optional OS key storage does.

## Report a vulnerability

**Do not put the details in a public issue.** Report it in private, on GitHub:

1. Open the [Security tab](https://github.com/Today20092/peerdrop/security) of this repository.
2. Select **Report a vulnerability**.
3. Say which commit and system you used, what an attacker can do, and the steps to repeat it.

If you cannot use that button, [open an issue](https://github.com/Today20092/peerdrop/issues/new) that says only that you have a security report. Leave out the details. A maintainer will then give you a private place to send them.

Never send a real link, token, spoken code or key, also not in private. Make new ones for the report.

A small project maintains PeerDrop in its free time. We promise no time for an answer or a fix, and we pay no rewards. We ask you to wait for a fix before you publish the details. We will name you in the published advisory if you want that.

## What is covered

We fix problems on the `main` branch only. A fix goes into the next release, and older releases get none.

We want to hear about a problem in any of these:

- the [version 1](docs/protocol/peerdrop-v1.md) and [version 2](docs/protocol/peerdrop-v2.md) specifications
- the Rust library and the `peerdrop` command
- the [Python peer](interop/python/README.md) and [our copy of swarm-discovery](crates/peerdrop/src/mdns/swarm/WAFT.md)
- the web page in `interop/web`

Two examples are a peer that writes outside the folder it was given, and `--trace-out` writing a name or an address.

The [clean-room client](interop/clean-room/README.md) is evidence from a trial. Nobody maintains it, so do not use it for real files.

## What nobody outside the project has reviewed

**No person outside the project has reviewed the security of PeerDrop.** In December 2026 two AI models from different companies reviewed it, each on its own. [What they read, and what we changed](docs/audits/2026-12-27-ai-security-reviews.md). For version 2.0 the project relies on those two reviews.

The [December 2026 internal review](docs/audits/2026-12-18-transfer-paths.md)
lists the controls checked during transfer optimization, the fixes and the
limits of the testing.

Spoken codes and pairing use cryptography that we built from [RFC 9382](https://www.rfc-editor.org/rfc/rfc9382). No person outside the project has reviewed it, so they are off by default. `--experimental-code` turns them on. Use a link for anything that matters.

The same rule holds for every experiment that adds cryptography or a new way to get access. It stays off until several AI models from different companies have reviewed it, each on its own ([#169](https://github.com/Today20092/peerdrop/issues/169)). That review comes just before the experiment turns on by default, and again when its code changes. Version 2.0 waits for none of these reviews.

The project cannot pay a reviewer. A review by a person is worth more, and anybody may do one at any time: [Review the security](CONTRIBUTING.md#review-the-security).

The access tokens and the writing of received files have tests, and have had no outside review either. The transport's encryption comes from [iroh](https://www.iroh.computer), which is a project of its own.

There are no signed programs. An archive that you [build yourself](docs/commands.md#build-an-archive) has a checksum beside it. The checksum shows a damaged file. It does not show who made the file.
