# The documents of PeerDrop, by purpose

Take the one that fits your job. The website shows the first three groups at [/docs](https://peerdrop.usewaft.app/docs). Everything under "Evidence" and "Plans and records" is for people who work on PeerDrop: you need none of it to use or build with it.

## Use the command

- [Commands](commands.md): install it, send, fetch, receive, recover, and give it to an agent
- [Connect to Waft](protocol/README.md): exchange files with the Waft app
- [Threat model](threat-model.md) explains who can see a transfer, where secrets live and how the optional OS key storage works
- [Report a bug](report-a-bug.md): without names or secrets

## Build with it

- [First verified transfer](protocol/minimal-v2.md): move a file, put a peer into an app or write your own, each with a prompt, commands and a check
- [Host application examples](bindings/application.md): a draft interface
- [Try a host and child process](bindings/stdio.md) with a generated file
- [Bundle LocalSend, Magic Wormhole or sendme in a Rust app](bindings/adapter-crates.md)
- [Try the MCP tools over standard streams](bindings/mcp-stdio.md) with one generated transfer
- [Install a local transfer helper](bindings/local-adapters.md) and [check upgrades and rollbacks](protocol/compatibility/local-programs.md)
- [Use it from another language](bindings.md): WebAssembly, UniFFI or a C ABI around the Rust library
- [Sources and storage of your own](bindings/storage.md): what a provider must do, and what the sender hears
- [Test your implementation](protocol/conformance.md): the verification kit, its checks and how to write an adapter
- [Rules by role](protocol/conformance/rules-v2.md): what each kind of peer must do
- [Compatibility profiles](protocol/conformance/profiles.md) and [the kit transport driver](protocol/conformance/driver.md)
- [Interoperability dashboard](protocol/compatibility/dashboard.md), [run two peers together](protocol/compatibility/pairs.md) or [search the directory](protocol/compatibility/directory.md)
- [Compatibility reports](protocol/compatibility/README.md): what each peer here passes
- [The rules that the kit leaves to a person](protocol/compatibility/hand-checks.md): how each one was checked, and what is open
- [What version 2.0 supports](support.md): systems, browsers and known limits
- [Packages](bindings/packages.md): which ones work outside this repository

To write a peer, follow the steps in [the skill](../skills/implement-peerdrop/SKILL.md). The [Rust library](../crates/peerdrop/README.md) has its own guide.

## The protocol

- [Version 2](protocol/peerdrop-v2.md): the wire rules. Stable, and [open to fixes](versioning.md#revise-version-2)
- [Message schema of version 2](protocol/schema/peerdrop-v2.schema.json): every field, bound and code
- [Version 1](protocol/peerdrop-v1.md): frozen. Older programs speak it
- [Versions and releases](versioning.md): what may change, and how to publish
- [Extensions](extensions.md): how an `x-` capability becomes part of PeerDrop
- Drafts of extensions: [content reuse](protocol/extensions/x-content-reuse.md), [striped transfers](protocol/extensions/x-striped.md), [WebRTC](protocol/extensions/x-webrtc.md), [local connections without iroh](protocol/extensions/lan-bindings.md), [straight from the browser](protocol/extensions/rtc-binding.md)
- [Receive grants](protocol/extensions/receive-grants.md): rules for a paired device that may leave files without a question. An experiment in the Rust library and the Python peer, off by default

## Evidence

- Transport studies for [direct LAN](protocol/extensions/direct-lan-study.md) and [standalone browsers](protocol/extensions/standalone-browser-study.md)
- [Text actions, preview costs and the limits of push](protocol/extensions/text-and-previews.md)
- [External bridge targets](protocol/compatibility/bridges.md) and [independent pairing review index](protocol/pairing-review-index.md)
- [Magic Wormhole adapter trials and remaining differences from Waft](protocol/compatibility/wormhole.md)
- [Which other file-sending apps could get an adapter?](bindings/adapter-candidates.md)
- [Should PeerDrop import files that FreeHole shared over Freenet?](protocol/extensions/freehole-adapter.md)
- [Should PeerDrop have a standalone browser WebRTC binding?](protocol/extensions/standalone-browser-evaluation.md)

Measurements and trials, each with its date, machine and limits.

- Speed: [two computers on a real network](benchmarks/real-network.md), [what saves bytes and time](benchmarks/transfer-performance.md), [time to first byte](benchmarks/ttfb.md), [time to pair](benchmarks/pair.md), [many small files](benchmarks/many.md), [very large lists](benchmarks/paging.md), [scheduling and rate limits](benchmarks/scheduling.md), [compression](benchmarks/compression.md), [content reuse](benchmarks/content-reuse.md), [QUIC flow control](benchmarks/windows.md), [one large file over a long way](benchmarks/long-distance.md)
- [Where a local transfer spends CPU time](benchmarks/processor.md)
- Speed in CI: [how a slowdown is caught](benchmarks/perf.md)
- [Score sanitized transfer and fresh-agent trials](benchmarks/trials.md) with synthetic examples
- Recovery: [resume and repair](benchmarks/recovery.md), [preparing a retry](benchmarks/retry.md), [soak test](benchmarks/soak.md)
- [A 10 GB file through a holder](benchmarks/hold.md): disk, memory and reading on one computer, and the steps for a run with a phone
- [Offline delivery guarantees](protocol/offline-delivery-baseline.md), [the storage decision](adr/0003-offline-delivery.md), [holder proposal](protocol/extensions/x-peerdrop-hold.md), [existing systems and terminology](research-holding-2026-12-27.md) and [proposed meeting cases](protocol/extensions/rendezvous-cases.md)
- [Meeting by voice via an HTTPS volunteer ring](protocol/extensions/rendezvous-review.md) and [global volunteer selection, proximity and churn](research-dht-rendezvous-2026-12-27.md)
- Relays: [how fast one is](benchmarks/relay.md), [how many to offer](benchmarks/relay-candidates.md)
- Platforms: [Android](benchmarks/android.md), [browser](benchmarks/browser-direct.md), [`local_only` by system](protocol/local-only-platforms.md) and [its physical trials](protocol/local-only-trials/README.md)
- [Routerless handoff, consent and slow links](protocol/routerless-handoff.md)
- Agents: [can one use the command?](protocol/agent-trials.md), [can one build a peer?](protocol/agent-build-trial.md)
- Release: [what was verified for version 2](benchmarks/release-verification.md)

## Plans and records

- [Work map](roadmap.md): every ticket of version 2, and where it stands
- [Goals of version 2](draft.md)
- Research: [how independent apps exchange files](research.md), [volunteer relays](research-volunteer-relays.md)
- [27 December 2026 review of browser transfers, app integration and compatibility reports](audits/2026-12-27-ecosystem.md)
- Reviews: [15 December 2026](audits/2026-12-15-peerdrop.md), [18 December 2026](audits/2026-12-18-transfer-paths.md), [26 December 2026](audits/2026-12-26-ecosystem.md), [how to run the next one](protocol/transfer-review-prompt.md)
- [Compatibility studies, fixes and remaining checks](audits/2026-12-26-interop-studies.md)
- [27 December 2026 security reviews by two AI models](audits/2026-12-27-ai-security-reviews.md)
- [1 January 2027 review of what version 2 could do better, compared with TLS, QUIC and HTTP](audits/2027-01-01-protocol-changes.md)
- [Review of extension names, upgrades and installed helpers](audits/2026-12-27-local-adapters.md)

## Work on PeerDrop

For human contributors and coding agents opening fixes or `repro-only` draft PRs (start at [CONTRIBUTING.md](../CONTRIBUTING.md) and [AGENTS.md](../AGENTS.md)).

- [Branch and Git workflow](branch-workflow.md): worktrees, Conventional Commits, `ci-ok` + `pr-title`, and merge policy
- [Verification map](agents/VERIFICATION.md): exact local proof command and CI gate per change kind
- [Hold model rules](agents/hold-model-rules.md): the rules that the Rust and Python model tests of `x-peerdrop-hold` check
- [Delivery model rules](agents/delivery-model-rules.md): the rules that the Rust and Python resuming-delivery model tests check
- [Permission model rules](agents/permission-model-rules.md): the rules that the Rust and Python model tests of tokens check
- [Pairing model rules](agents/pairing-model-rules.md): the rules that the Rust and Python model tests of pairing check
- [Autopilot and parallel agents](agents/AUTOPILOT.md): isolated homes/ports, who reviews and merges a pull request, and safely finishing external fork PRs
- [Issue tracker](agents/issue-tracker.md) and [triage labels](agents/triage-labels.md): GitHub conventions and PR triage
- [Domain docs](agents/domain.md) and [ADRs](adr/README.md): vocabulary rules (`GLOSSARY.md`) and decision index
- [Shared transfers and the public application API](adr/0001-public-transfer-api.md) explains which changes belong upstream.
- [What the command tells an agent](adr/0002-command-output-for-agents.md) explains the fields of its JSON output.
- [Adapter crates](adr/0005-rust-adapter-crates.md) explains why each foreign program gets its own Rust crate.
