# PeerDrop Glossary

Canonical vocabulary for the PeerDrop protocol, Rust library, CLI, Python peer, and conformance tooling. Authoritative wire rules live in the linked specifications; this glossary defines terms so humans and agents use the same words everywhere.

## Applications and implementations

**Reference application**. Waft shows how a product uses the public PeerDrop interfaces. It has no authority over the wire rules.

**Reference implementation**. The Rust library implements the specification. The Python peer independently checks that the specification is sufficient.

**Compatibility adapter**. An optional implementation of a different protocol behind the application interface. Its guarantees come from the selected protocol. See [ADR 0001](docs/adr/0001-public-transfer-api.md).

## Protocol and identity

**Protocol v1 / v2**:
The two PeerDrop wire protocols: `/peerdrop/1` (frozen; still answered by Waft and PeerDrop) and `/peerdrop/2` (frozen at 2.0, default in `peerdrop`, the Rust library, and the Python peer). See [peerdrop-v1.md](docs/protocol/peerdrop-v1.md), [peerdrop-v2.md](docs/protocol/peerdrop-v2.md), and [versioning.md](docs/versioning.md).
_Avoid_: legacy protocol, new protocol

**Peer**:
Any program speaking `/peerdrop/1` or `/peerdrop/2`. On a connection, the **initiator** dials and the **acceptor** listens; on a transfer, the **sender** supplies bytes and the **receiver** checks and saves them.
_Avoid_: client/server (when referring to protocol endpoints in general)

**Peer ID**:
A **Peer**'s cryptographic Ed25519 identity authenticated by the transport, distinct from untrusted display labels (`app`, `device_name`, `device_kind`). See [peerdrop-v2.md §2.2 & §8.1](docs/protocol/peerdrop-v2.md#81-fingerprints).
_Avoid_: device name, node name

## Invitations, access, and transfers

**Link & Token (`pdt_...`)**:
A `peerdrop://v2/...` (or v1) invitation carrying a **Peer ID**, optional routing hints (`a=`, `r=`, `h=`), and an optional capability token secret (`pdt_...`) granting scoped `push` or `pull` access with optional limits (`uses`, `expires`, `max_total_bytes`, `first_peer`). Link files (`.secret`) are passwords: pass by path, never print or commit. See [peerdrop-v2.md §8.2](docs/protocol/peerdrop-v2.md#82-tokens) and [§10.1](docs/protocol/peerdrop-v2.md#101-links).
_Avoid_: share URL (when it carries a secret token), API key

**Receive grant**:
A record on the receiver that lets one paired **Peer** leave files in one folder without a question, within limits. An experiment that nobody has reviewed: in the Rust library behind a feature, and in the Python peer, off by default in both. It has no secret and is not on the wire. See [receive-grants.md](docs/protocol/extensions/receive-grants.md).
_Avoid_: trusted device, auto-accept (a token policy)

**Offer**:
The `offer` control message listing the items (`file`, `dir`, `text`) in a transfer, identified by `transfer_id` and `delivery_id`, sent before any data stream opens. See [peerdrop-v2.md §6.1](docs/protocol/peerdrop-v2.md#61-offer).
_Avoid_: upload request, push manifest (use `offer` for the message and manifest/paged manifest for its item list)

**Slot**:
A public integer (`1`–`999`, no leading zeros) paired with three secret words in the experimental spoken-code rendezvous (`x-short-code` / `x-pake-pair`), advertised in mDNS TXT (`slot=<n>`) so nearby peers locate the code without a central server. Off by default pending a last review by several AI models (#169). See [peerdrop-v2.md §11.2](docs/protocol/peerdrop-v2.md#112-meeting-by-code-x-short-code-and-x-pake-pair).
_Avoid_: room number, channel

**Locator**:
The three public numbers that start a code of the experimental `x-rendezvous`, such as `417-829-361`: the last one is the **Slot**. Both devices work out from it which volunteers hold the **hint**, a link without a token that says where the listening device is. See [peerdrop-v2.md §11.12](docs/protocol/peerdrop-v2.md#1112-meeting-by-code-across-networks-x-rendezvous).
_Avoid_: room code, mailbox

**Control vs Data Stream**:
The two stream kinds on a session: bidirectional length-prefixed JSON **control streams** carry negotiation and receipts (`hello`, `offer`, `accept`, `complete`, etc.), while unidirectional binary `PDD2` **data streams** carry file bytes (`mode=0` whole/prefix-resumed with BLAKE3 trailer, `mode=1` Bao-verified ranges). See [peerdrop-v2.md §3](docs/protocol/peerdrop-v2.md#3-control-messages) and [§7](docs/protocol/peerdrop-v2.md#7-data-streams).
_Avoid_: signaling socket, payload channel

## Routing and relays

**Route Policy (`auto`, `direct_only`, `local_only`, `private_only`)**:
The four-level fail-closed network policy controlling public lookup, signaling relays, direct paths, and payload relays, enforced before dialing and intersected column-by-column between two **Peers**. There is no `relay_only` policy. See [peerdrop-v2.md §5](docs/protocol/peerdrop-v2.md#5-route-policy) and [peerdrop-v2.schema.json](docs/protocol/schema/peerdrop-v2.schema.json).
_Avoid_: network mode, `relay_only`

**Volunteer Relay**:
A community-hosted iroh relay started with `peerdrop relay run` (and optionally announced via experimental `x-relay-list`) that forwards encrypted traffic without seeing file content; treated as public under **Route Policy**. See [commands.md](docs/commands.md) and [peerdrop-v2.md §11.8](docs/protocol/peerdrop-v2.md#118-volunteer-relays-x-relay-list).
_Avoid_: proxy server, storage relay

## Extensibility and conformance

**Capability (`x-` experimental vs stable)**:
A feature string advertised in `hello` that takes effect only when both **Peers** list it. Seven stable v2.0 capabilities (`multi_transfer`, `pause`, `bao_ranges`, `paged_manifest`, `token`, `fetch`, `delivery`); experiments start with `x-`, stay off by default, and promote under [extensions.md](docs/extensions.md). See [peerdrop-v2.md §4.3–§4.4](docs/protocol/peerdrop-v2.md#43-capabilities).
_Avoid_: plugin, feature flag (for wire-negotiated capabilities)

**Contract Digest (`contract_blake3`)**:
The single BLAKE3 hash computed by the **Conformance Kit** over `peerdrop-v2.md`, `peerdrop-v2.schema.json`, `rules-v2.json`, and all `*-v2.json` fixtures; identifies the exact v2 contract a report tested. See [versioning.md](docs/versioning.md#the-protocol).
_Avoid_: protocol hash, spec version

**Conformance Kit (`kit.py`)**:
The offline loopback test harness (`interop/python/kit.py`) that drives any **Peer** through a JSON-lines adapter, validates every message against the JSON Schema, runs fixtures and scenarios for a claimed role, and writes a schema-validated report. See [conformance.md](docs/protocol/conformance.md#check-a-version-2-peer).
_Avoid_: integration suite, smoke test

**Compatibility Report**:
A sanitized JSON report (summarized in [docs/protocol/compatibility/README.md](docs/protocol/compatibility/README.md)) generated by `interop/python/compatibility.py`, recording a **Peer**'s `pass`, `fail`, or `incomplete` verdict and per-rule outcomes for one **Contract Digest** and commit.
_Avoid_: test log, benchmark report

## Diagnostics

**Allowlisted Trace (`doctor` / `--trace-out`)**:
Privacy-safe diagnostic output from `peerdrop doctor` and `--trace-out trace.jsonl`, built strictly from an allowlist of numbers, booleans, and fixed program words in [trace.rs](crates/peerdrop-cli/src/trace.rs) — never filenames, device names, **Peer ID**s, IP addresses, **Link & Token** secrets, or raw error text. See [report-a-bug.md](docs/report-a-bug.md).
_Avoid_: debug log, scrubbed log
