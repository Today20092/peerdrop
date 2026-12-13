# Candidate ticket map

The [draft](draft.md) describes the intended user experience. Each group below is a proposed parent issue. Numbers are local proposal IDs. A dash means work can start immediately. Only genuine prerequisites appear here. Experiments may end with a documented decision to defer. Stable release requires a decision on every experiment, including any still open.

For each new wire behaviour publish a positive case, refusal case, fallback case and an exchange between independent programs. For platform experiments publish the environment, observations, limitations and decision. No proposal ID is a GitHub issue number.

## Compatibility

| ID | Ticket | Blocked by | Demonstration |
|---|---|---|---|
| 1 | Run a minimal cross-app transfer | – | Prove one iroh sender and one receiver exchange, decline and cancel with v1 fixtures and independent binaries. |
| 2 | Negotiate identity, features and limits | 1 | Show authenticated peer separately from app label, choose safe common limits and fail closed on missing requirements. |
| 3 | Publish profile checks | 2 | Produce versioned machine-readable role reports, negative cases and a reproducible self-certification process. |
| 4 | Open a universal invitation | 1 | Round-trip links and QR across two apps, app chooser and HTTPS wrapper without leaking secrets. |

## Connection

| ID | Ticket | Blocked by | Demonstration |
|---|---|---|---|
| 5 | Find nearby peers offline | 1 | Discover once across LAN, IPv6 and VPN interfaces. Exercise manual address and hotspot fallback when multicast fails. |
| 6 | Enforce route policy | 1 | Prove automatic, direct-only and local-only behaviour with independent traffic capture, including path loss. |
| 7 | Choose private relays | 6 | Connect through an approved relay from the CLI, disable public fallback and expose the actual path. |
| 8 | Exchange by spoken code | 1 | Demonstrate expiring one-use rendezvous with reviewed PAKE design, failed guesses and replay tests. |
| 9 | Pair and forget two apps | 2 | Verify keys by QR, reconnect privately, distinguish key changes and withdraw trust. |
| 10 | Restrict a grant to one peer | 1 | Test explicit binding and racing first redemption, expiry, revocation and retry without widening access. |
| 11 | Test direct browser feasibility | 6 | Compare authenticated WebRTC data channels with iroh relay transfer and record compatibility, setup cost and fallback. |
| 12 | Test discovery without a router | 5 | Prove an offline mobile path or document platform barriers and a hotspot fallback. |

## Recovery

| ID | Ticket | Blocked by | Demonstration |
|---|---|---|---|
| 13 | Build a recovery benchmark | 1 | Cut a v1 transfer at reproducible offsets, restart both peers and record disk reads, wire bytes and final hashes. |
| 14 | Resume across desktop restarts | 13 | Recover a durable checkpoint after process loss, reject changed sources and expire abandoned state. |
| 15 | Verify and repair ranges | 13 | Compare verified iroh ranges to prefix recovery, reject invalid proofs and resend only damaged or missing ranges. |
| 16 | Pause and retry selected items | 14 | Pause one file, cancel another, restart and finish the remainder without duplicate copies. |
| 17 | Recover a lost final receipt | 1 | Retry after save and lost acknowledgement, check delivery read-only and distinguish unknown from saved. |
| 18 | Survive a network change | 6,14 | Move between interfaces, resume on approved paths and stop when policy would be violated. |
| 19 | Restore mobile transfers | 14 | Resume after process death on a physical phone with permission loss, quota and background restrictions. |
| 20 | Recover browser downloads | 13 | Test durable storage and tab reloads with a truthful restart fallback and no false save claim. |

## Trees and controls

| ID | Ticket | Blocked by | Demonstration |
|---|---|---|---|
| 21 | Transfer a very large tree | 2 | Page a bounded snapshot above 10,000 entries, preserve empty directories and resume between pages. |
| 22 | Resolve naming conflicts safely | 1 | Exercise normalization, case, reserved names, traversal, long paths and safe skip, rename or replacement. |
| 23 | Preserve optional metadata | 2,22 | Round-trip timestamps and explicitly approved executable bits and links. Refuse escaping targets. |
| 24 | Stream with limited storage | 1 | Reserve space across concurrent transfers, bound unknown-length input and clean up after exhaustion. |
| 25 | Request and preview selected files | 2 | Limit a request to an authorized share, bound previews and receive only selected items. |
| 26 | Extend a running delivery | 2 | Use a related offer with separate consent, per-item progress, waiting reasons and accurate outcomes. |

## Performance

| ID | Ticket | Blocked by | Demonstration |
|---|---|---|---|
| 27 | Measure direct transfer performance | 1 | Publish reproducible LAN, WAN, slow link and relay results for large files and small trees against suitable peers. |
| 28 | Batch small files | 27 | Measure bounded batches against independent streams and preserve individual outcomes after failure. |
| 29 | Adapt concurrency to link quality | 27 | Compare bounded scheduling on fast and constrained paths, including loss and memory pressure. |
| 30 | Evaluate bounded compression | 27 | Measure compressible and already-compressed inputs and enforce output and CPU limits. |
| 31 | Reuse authorized content | 15,27 | Measure exact duplicate reuse without revealing unrelated file presence or bypassing verification. |
| 32 | Send only changed ranges | 15,27 | Measure an edited file against full transfer, reject stale bases and recover safely. |

## Developer adoption

| ID | Ticket | Blocked by | Demonstration |
|---|---|---|---|
| 33 | Install outside the repository | 1 | Ship tested CLI archives with checksums for Windows, Linux and macOS and prove a standalone Rust consumer. |
| 34 | Verify registry packaging | 33 | Test packaged dependencies including Windows discovery outside workspace patches and document release order. |
| 35 | Build a non-Rust app integration | 1 | Demonstrate a small third-party-style client and evaluate JS, Python, Kotlin, Swift, C#, Go and C binding routes. |
| 36 | Publish governance and compatibility results | 3 | Document extension review, disclosure, version policy, reproducible badges and a directory with evidence. |

## Release

| ID | Ticket | Blocked by | Demonstration |
|---|---|---|---|
| 37 | Validate the candidate | 3,4,7,8,9,10,16,17,18,19,20,21,23,24,25,26,33,35 | Run cross-version and physical-device matrix, review security and record explicit decisions for every experimental feature. |
| 38 | Publish the stable contract | 36,37 | Publish exact wire rules, fixtures, packages, support matrix, migration and rollback instructions. Unblock Waft only after release. |
