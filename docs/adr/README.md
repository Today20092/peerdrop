# Architecture Decision Records (ADRs)

Lightweight index of architectural decisions for PeerDrop. See [docs/agents/domain.md](../agents/domain.md) and [GLOSSARY.md](../../GLOSSARY.md) for how agents consume these records.

## Where existing decisions already live

PeerDrop was extracted from Waft under [Waft ADR 0019](https://github.com/Today20092/waft/blob/main/docs/adr/0019-open-transfer-protocol.md). Most foundational decisions are already documented in their authoritative repository docs rather than duplicated as separate ADRs:

| Document | Decisions recorded |
| --- | --- |
| [docs/protocol/peerdrop-v1.md](../protocol/peerdrop-v1.md) | Frozen `/peerdrop/1` wire contract, explicit non-goals (not folder sync or store-and-forward), and iroh transport binding |
| [docs/protocol/peerdrop-v2.md](../protocol/peerdrop-v2.md) | `/peerdrop/2` standalone wire architecture, 4-level fail-closed route policy, `PDD2` streaming and Bao ranges, token proofs, and `x-` experiments |
| [docs/versioning.md](../versioning.md) | Separate versioning tracks for protocol, Rust crate (`#[non_exhaustive]`), CLI JSON interface, and conformance kit reports |
| [docs/extensions.md](../extensions.md) | `x-` experiment lifecycle, promotion bar (measurements, independent second peer, bad-input vectors, security review by AI models for crypto/access) |
| [docs/roadmap.md](../roadmap.md) | v2.0 release gates vs `Post-v2` experiments, plus closed/merged ticket decisions (`#33` into `#47`, `#39` into `#38`, browser WebRTC deferred) |
| [docs/research.md](../research.md) | Design rationale comparing iroh, Bao verified streaming, sparse recovery, tus, Reticulum, LocalSend, croc, and WebRTC |

## Numbered ADRs

Add a numbered file here when a new cross-cutting decision is not already owned by a protocol spec section or extension RFC (for example: repository-wide build/packaging architecture, storage engine shifts, or deliberate non-obvious constraints).

| ADR | Decision | Status |
| --- | --- | --- |
| [0001](0001-public-transfer-api.md) | Shared transfers belong behind PeerDrop’s public API | Accepted |
| [0002](0002-command-output-for-agents.md) | The command tells an agent everything in fields of its one reply | Accepted |
| [0003](0003-offline-delivery.md) | Try holding on a chosen device and defer third-party storage | Accepted for design |
| [0005](0005-rust-adapter-crates.md) | An app bundles a foreign protocol as a Rust crate beside the library | Accepted |

## How to add a new ADR

1. Scan `docs/adr/` for the highest existing number and increment by one: `docs/adr/0001-short-kebab-title.md`.
2. Keep it short — one to three sentences stating **context**, **decision**, and **why** is enough:

```md
# Short title of the decision

Context, what we decided, and why (1–3 sentences).

## Considered options (optional)
- Option A — rejected because…

## Consequences (optional)
- Non-obvious downstream effect…
```

3. Add a row to the **Numbered ADRs** table above in the same PR.
4. When a decision is superseded, write a new ADR that notes the old approach under **Considered options** and remove the superseded file (Git preserves history).
