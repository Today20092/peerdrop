# PeerDrop cross-app transfer specification · working draft

## Problem Statement

I want to send a folder from an editor to a phone running a different app. I should be able to choose the recipient, know whether my files go directly to them, and continue after a broken connection. Neither person should need to install the other's app. Today two implementations can follow the message rules yet share no transport. Recovery, available connection methods and what “saved” means also vary by platform.

## Solution

Use iroh as the common way to connect. Keep a small send or receive implementation useful. Publish testable profiles for richer apps, with dependable recovery for large files as a first-class requirement. Any developer can implement the spec, run the checks offline and publish results without joining a service. The existing [v1 rules](protocol/peerdrop-v1.md) remain the released contract. Everything below that extends them is proposed until its messages, limits, examples and negative cases ship together.

## User Stories

1. As a person sending a photo, I want to choose a nearby app once even if it advertises several services, so that I avoid sending twice.
2. As a recipient, I want to see the application and verified peer separately, so that I know what I am approving.
3. As a traveller, I want to use a QR code, address or nearby discovery without public infrastructure, so that I can share on an isolated network.
4. As a remote sender, I want to read out a short one-use code, so that we can connect without exchanging a long link.
5. As a returning recipient, I want to pair once and revoke later, so that I control repeat access.
6. As a link owner, I want to limit a grant by direction, destination, peer, expiry and uses, so that I can safely delegate one task.
7. As a browser user, I want to open the same invitation as a native app, so that I can receive without installing software.
8. As a privacy-conscious sender, I want to choose direct-only or local-only and see changes in path, so that my restrictions survive reconnects.
9. As an operator, I want to select approved private infrastructure, so that transfers stay inside policy.
10. As a person on a train, I want to pause, switch networks and restart both apps, so that I keep verified progress.
11. As a phone owner, I want to recover after the OS terminates an app, so that a large transfer can finish over several sessions.
12. As a recipient with limited disk, I want to accept selected items and see the space required, so that I can avoid a partial write.
13. As a photographer, I want to send a large tree with empty folders and timestamps, so that I can reconstruct an album.
14. As a cross-platform recipient, I want to resolve conflicting names safely, so that my files survive intact.
15. As a developer, I want to send scripts and links with explicit permission, so that dangerous metadata is never silently applied.
16. As a data producer, I want to stream an unknown length, so that I can send without staging a copy.
17. As a sender, I want to add another item and cancel or retry one file, so that the remaining files can finish.
18. As a recipient, I want to request selected files and opt into bounded previews, so that I can choose before downloading.
19. As a sender, I want to check a lost final reply, so that I can distinguish saved, partial and unconfirmed deliveries.
20. As a person with poor connectivity, I want to transfer only missing verified data, so that I avoid paying twice for the same bytes.
21. As a developer, I want to implement either role and negotiate supported limits, so that I can interoperate with a larger app.
22. As a maintainer, I want to run published vectors and live tests against independent software, so that I can demonstrate exactly what works.
23. As an app author, I want to use a packaged SDK or command without Waft, so that I can ship independently.
24. As an implementer, I want to propose extensions and test old peers, so that I can improve the protocol without fragmenting it.

## Implementation Decisions

### Common contract

- Preserve the separation in [ADR 0019](https://github.com/Today20092/waft/blob/main/docs/adr/0019-open-transfer-protocol.md). All certified cross-app profiles must implement the common iroh binding for their role. Keep the wire rules independent of language and storage. A second transport alone does not qualify. Never require a Waft account, key service, blob store or release cycle.
- Publish a profile matrix by role, binding, protocol major and platform. A minimal sender and receiver must exchange one verified file, accept or refuse, cancel and report per-item outcomes. A full native peer must also handle both directions, discovery, trees, token grants, durable retries, recovery and delivery checks. A browser declares actual persistence and path support. A restricted receiver cannot claim durable recovery.
- Start from v1 hello, encrypted probe and app field. Treat labels as untrusted text. Identify the authenticated endpoint separately from the app, installation and person. Negotiate only shared extensions and the smaller applicable limits on bytes, item count, streams and metadata. Unknown optional hints can be ignored. Stop before content if required semantics would be lost. Never downgrade authorization, confidentiality or route policy.
- Specify canonical links, QR payloads, safe web wrapping and app chooser behaviour. Preserve peer, direction, addresses and secret across handoff. Keep secrets out of telemetry, logs and preview fetches. Reject ambiguous parameters and wrong versions. Use a different ALPN and link major for incompatible experiments. Keep v1 regression tests and require explicit compatibility decisions before stabilization.

### Connection and consent

- Support nearby, direct address, QR, link, private discovery, previously paired devices and short codes. Exercise IPv4, IPv6, multiple interfaces, VPNs, denied permissions, no internet and a local hotspot. Treat creation of an offline network as a platform capability.
- Authenticate the intended endpoint when redeeming a code. Specify a reviewed PAKE, rendezvous lifecycle, bounded guesses, expiration and replay handling before enabling it. Separate one-time exchange from explicit mutual trust. Define key change, lost-device recovery, revocation and simultaneous first use. Pairing alone grants no folder access.
- Automatic mode prefers direct and reports relay use. Direct-only permits coordination but zero file payload on a relay. Local-only forbids external lookup, relay and nonlocal endpoints. Private mode allows only configured infrastructure. Enforce the intersection on every path change or pause with a reason. Test with network observations independent of the UI. Distinguish connection setup from file traffic.

### Recovery and delivery

- Keep a stable delivery ID per recipient across attempts. Bind partial state to authenticated parties, item, content identity and grant. Persist verified ranges atomically with a bounded retention policy. Revalidate disk contents before trusting a checkpoint. Never mix revisions or expose a partial as complete. Define behaviour on expiry, revocation, quota loss, source change, cancellation and cleanup after a crash.
- Use the v1 prefix check as control. Compare authenticated ranges using BLAKE3 verified streaming against prefix restart. Specify root commitment, proof and range bounds, sparse or overlapping requests, out-of-order delivery, corruption repair and final whole-file verification. Count disk rereads separately from retransmitted bytes. Keep one-pass streams available. Non-seekable sources must disclose when restart is the only safe option.
- Pause preserves resumable state. Explicit cancel ends the selected work and releases reservations according to disclosed retention rules. Retry only unfinished items. Additions use a linked new offer that needs consent. A delivery check is read-only. A lost receipt stays unconfirmed until verified. A browser handing off a download may only report what it can prove.

### Trees, controls and performance

- Give paged manifests a stable snapshot, item IDs and bounded totals. Test above 10,000 items, deep and empty folders, files changing during enumeration, unknown sizes and interruption between pages. Never bypass total limits by paging.
- Preserve originals when names collide across case, Unicode normalization, reserved names or path lengths. Default to safe rename or skip. Require explicit replacement, use atomic commit where supported and report actual outcome per item. Reject traversal and escaping links. Preserve safe timestamps where possible. Require separate opt-in for executable permissions and symbolic links.
- Define per-item progress, waiting, rejection, selective fetch, inbound requests, bounded opt-in previews and space reservations. Limit untrusted metadata before decoding. Disclose capacity only with consent.
- Measure batching, adaptive concurrency, compression, delta and deduplication independently. Bound decompression and memory. Never expose an oracle for unrelated files. Reuse only authorized content. Retain a simple fallback when gains are absent. Measure first byte, goodput, completion time, wire bytes, verified bytes reused, disk I/O, CPU and peak memory on identical devices and inputs. Report direct and relay results separately.

## Testing Decisions

Test through the public behaviour of two independent apps. Pair the Rust command with the Python implementation in both directions. Keep deterministic JSON conversations and exact wire fixtures for each changed rule, including refusal and fallback. Build a third program outside this workspace. Run v1 against new, new against new and mismatched capability combinations. A shared library in two shells counts as one implementation.

Run loopback fault injection separately from real desktop-to-desktop, physical mobile and browser checks. Interrupt before acceptance, mid-file, after verification and after save before receipt. Restart either side and both. Corrupt one stored range, change the source, fill the disk, revoke access and migrate networks. Assert byte equality, one final copy, truthful result and bounded resource use. For range recovery show that intact verified ranges are not resent. Publish failures and unsupported cases alongside passes.

## Out of Scope

Folder synchronization, public swarming, cloud storage, offline holding, social identity and Waft-specific contact or History policy remain application features. No mandatory Pear, Reticulum or WebRTC runtime. No production claims from loopback measurements.

## Further Notes

A stable successor needs a complete normative wire document and fixtures, independently reproduced transfers, a profile-specific public report, security review, migration guidance, versioned packages and a rollback path. Every proposed extension must ship, be explicitly deferred with evidence, or be removed from the stable claim. Keep [Waft adoption](https://github.com/Today20092/waft/issues/634) gated until that release. See the [research](research.md) and [proposed work map](roadmap.md).
