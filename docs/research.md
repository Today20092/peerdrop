# How independent apps can exchange a file and recover interrupted work

Three problems sound similar. A file-sharing **application** owns screens and contacts. A **replication system** keeps multiple copies in sync over time. An **interoperable file-transfer protocol** lets unrelated applications agree on a finite delivery. The last one fits here because the recipient chooses what to accept, and the sender needs an answer about that delivery.

## Vocabulary in design priority order

| Term and source | What it means here | What to ask an implementer to demonstrate |
|---|---|---|
| 1. [Transport binding](protocol/peerdrop-v1.md#41-transport-mapping) | A mapping from messages to real connections gives different apps a common route. | Send from an independent client over the iroh binding. |
| 2. [Capability negotiation](protocol/peerdrop-v1.md#23-version-and-capability-negotiation) | Peers agree which optional features they can both use. | Transfer to a minimal peer without discarding a required restriction. |
| 3. [Conformance](protocol/conformance.md) | Repeatable tests establish which rules a program implements. | Publish results by role, platform and version. |
| 4. [Verified streaming](https://github.com/n0-computer/iroh-blobs) | Proofs let a receiver check requested byte ranges against a content commitment. | Repair a corrupt range without trusting an old checkpoint. |
| 5. [Sparse replication](https://docs.pears.com/building-blocks/hypercore) | A peer can keep only selected verified parts of a larger dataset. | Resume a file with holes after a process dies. |
| 6. [Block exchange](https://docs.syncthing.net/specs/bep-v1.html) | Peers request only missing or outdated blocks. | Transfer an edited file with less traffic than a full copy. |
| 7. [Upload offset](https://tus.io/protocols/resumable-upload) | A receiver reports the next position for a sequential upload. | Reconcile two different views of progress without losing bytes. |
| 8. [Relay fallback](https://docs.iroh.computer/concepts/relays) | An intermediary can forward encrypted traffic when direct connectivity fails. | Verify whether file bytes crossed a relay during migration. |
| 9. [Topic-based discovery](https://docs.pears.com/building-blocks/hyperswarm) | A shared topic lets peers find one another. | Compare private rendezvous with visible local discovery. |
| 10. [Password-authenticated key exchange](https://magic-wormhole.readthedocs.io/en/latest/welcome.html) | A short shared code helps two people establish an authenticated connection. | Test wrong codes, retries, expiration and reuse. |
| 11. [Resource advertisement](https://reticulum.network/manual/reference.html#RNS.Resource) | A sender offers a transfer before sending the accepted data. | Demonstrate refusal and progress on a constrained link. |
| 12. [Merkle roots](https://www.bittorrent.org/beps/bep_0052.html) | One digest commits to a tree of pieces. | Detect a substituted piece and bound the proof size. |

## Where to borrow ideas

**Replicated storage.** Pear combines Hyperswarm discovery, Hypercore verified reads and a [Hyperdrive filesystem](https://docs.pears.com/building-blocks/hyperdrive) with separate metadata and blobs. Syncthing and BitTorrent provide useful comparisons for missing blocks and integrity. Borrow verified ranges and snapshot identity. A one-time send cannot assume an ongoing shared log, public hashes or permission to read another folder.

**Constrained networks.** Reticulum Resources coordinate segmentation, checksums, optional compression and progress. Its [implementation](https://raw.githubusercontent.com/markqvist/Reticulum/master/RNS/Resource.py) uses different window limits for slow and fast links. Measure useful progress under severe bandwidth limits. Leave packet retransmission and congestion control to QUIC. Segment progress alone does not establish durable recovery after both apps restart.

**Resumable uploads.** The tus offset is a useful simple control for sequential streams. PeerDrop needs authenticated peer and grant continuity, a verified final file, and a way to recover the last receipt across two independent processes. A server remembering a byte count cannot establish those by itself.

## Connection choices

[LocalSend](https://github.com/localsend/protocol) documents multicast discovery and alternatives. Test multicast-disabled networks. Magic Wormhole demonstrates human-scale codes. [croc](https://github.com/schollz/croc) illustrates why direct paths and fallback policy should be visible separately. [WebRTC data channels](https://www.w3.org/TR/webrtc/) merit a browser feasibility test with authenticated signaling. A browser supporting WebRTC alone cannot talk directly to an iroh-only endpoint. Keep iroh mandatory for the common profile. See also the [earlier comparison](https://github.com/Today20092/waft/blob/main/docs/research/peerdrop-vs-localsend-and-croc.md).

## Blind spots and brief

Treat app names as claims, avoid leaking file presence through deduplication, and distinguish data written to a stream from files durably saved. Measure recovery costs in disk reads as well as bytes on the wire. Keep tests for malicious names, unknown sizes, finite storage, changing inputs, dead receivers and expired grants. These are design comparisons, with no new comparative speed measurements.

**Brief.** Build an open interoperable transfer protocol over a shared iroh binding. Negotiate capabilities, authenticate peers, enforce route and consent policy, and recover a finite delivery with verifiable progress and per-item results. Publish role-based conformance evidence so a developer can implement either end independently.
