# Domain Docs

PeerDrop is a single-context repository. Consume its domain documentation before exploring code, writing specs, or naming new APIs.

## Read before exploring

- **[GLOSSARY.md](../../GLOSSARY.md)** at the repo root: canonical PeerDrop terms and avoided synonyms.
- **[docs/adr/README.md](../adr/README.md)**: index of architectural decisions and where existing protocol/versioning decisions live (`docs/protocol/peerdrop-v1.md`, `docs/protocol/peerdrop-v2.md`, `docs/versioning.md`, `docs/extensions.md`, `docs/roadmap.md`, `docs/research.md`).

## Layout

```text
/
├── GLOSSARY.md
└── docs/
    ├── adr/
    │   ├── README.md
    │   └── NNNN-short-title.md   (added when new cross-cutting decisions arise)
    └── protocol/
        ├── peerdrop-v1.md
        ├── peerdrop-v2.md
        └── schema/peerdrop-v2.schema.json
```

## Vocabulary rules

- Reuse the exact terms defined in [GLOSSARY.md](../../GLOSSARY.md) in code identifiers, CLI flags, JSON fields, issue titles, tests, and docs. Do not introduce synonyms the glossary marks under `_Avoid_`.
- Keep wire rules in [docs/protocol/peerdrop-v2.md](../protocol/peerdrop-v2.md) and [docs/protocol/schema/peerdrop-v2.schema.json](../protocol/schema/peerdrop-v2.schema.json). `GLOSSARY.md` defines concepts and links to those sources without duplicating normative rules.
- If a change introduces or promotes a stable domain term, update `GLOSSARY.md` in the same PR.

## Decision conflict rule

If a proposed change contradicts an existing ADR or an established decision in the spec, versioning, or extension docs, flag the conflict explicitly in the PR or issue before implementing:

> _Contradicts `<ADR or doc section>`, proposed to reopen because…_
