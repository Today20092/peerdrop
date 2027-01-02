# PeerDrop v2: peer-to-peer file transfer protocol

- **Status:** Stable, not frozen, for `/peerdrop/2`. Peers that are released go on working. This covers the baseline and seven capabilities (§4.3), including their [schema](schema/peerdrop-v2.schema.json) and [test vectors](fixtures). [Revisions](../versioning.md#revise-version-2) of this text are listed by date. The `x-` experiments (§4.4 and §11) and their vectors may change.
- **Wire name (ALPN):** `/peerdrop/2`. **Link:** `peerdrop://v2/...`. **`protocol`:** `2`.
- **Licence:** CC0-1.0, or MIT OR Apache-2.0, at your option.

This document is complete. You can build a peer from it alone. MUST, MUST NOT, SHOULD and MAY have the meaning of RFC 2119.

Three sources say the same thing in different forms:

| Source | Holds |
| --- | --- |
| This document | Every rule |
| [`schema/peerdrop-v2.schema.json`](schema/peerdrop-v2.schema.json) | Every control message, field, bound, capability, limit and code, for a program to check |
| [`fixtures/*-v2.json`](fixtures) | Exact bytes and expected results, good and bad |

Tests keep them equal. If you find that they differ, that is a bug in the contract.

## 1. Overview

PeerDrop moves files and folders straight from one device to another, encrypted end to end, with no account and no server of its own. A peer sends small JSON **control messages** on two-way streams and raw file bytes on one-way **data streams**.

Not part of PeerDrop: folder synchronisation, storage for a peer that is offline, contact lists, and any web domain.

| Word | Meaning |
| --- | --- |
| Initiator, acceptor | The peer that opened the connection, and the other one |
| File sender, file receiver | The peer that has the files, and the one that gets them. Either can be the initiator |
| Item | One file or one directory of an offer |
| Transfer | One attempt, named by `transfer_id` |
| Delivery | What one or more attempts are for, named by `delivery_id` |
| Effective limit | The smaller of the two peers' values (§4.5) |
| `peer_id` | The identity that the transport proved, in text. Labels such as `device_name` prove nothing |

### 1.1 The smallest peer

A minimal peer implements the **baseline** and sends `"capabilities": []`. Two baseline peers can always exchange files. Read these sections:

| You build | Read |
| --- | --- |
| A minimal sender | §2 to §5, §6.1 to §6.4, `progress` in §6.6, §6.7, §6.8, §7.1 to §7.3, §7.6, §10.1, and one rule of §9.4: it takes `complete` as an answer to its `offer` |
| A minimal receiver | The same, and §9.1 to §9.3, and `probe` in §10.2, which it answers |

The exchange of a minimal sender and receiver, all on control stream 0 but for the file bytes:

| Step | Who | What |
| --- | --- | --- |
| 1 | Initiator | Opens stream 0, sends `hello` |
| 2 | Acceptor | Sends `hello` |
| 3 | Initiator | Sends `offer` |
| 4 | Acceptor | Asks its person, then sends `accept` (or `decline`, and the sender MAY offer again) |
| 5 | Initiator | Opens one data stream per accepted file: header, bytes, 32-byte digest, end |
| 6 | Acceptor | Checks each digest, gives each file its name, sends `complete` |
| 7 | Initiator | Closes the connection with code `0` |

## 2. Transport

### 2.1 What a transport must give

A reliable, ordered, encrypted stream transport that proves both peers' identities. It offers two-way **control streams**, and one-way **data streams** that the file sender opens.

**Stream numbers.** The n-th control stream (from 0) that the initiator opens has number `4n`. The n-th that the acceptor opens has number `4n + 1`. These are the QUIC stream ids, so an iroh peer can read them or count. Only token proofs (§8.3) use them.

**Control messages never carry addresses** of the transport.

### 2.2 The iroh binding

- **`peer_id`:** the `EndpointId`, a 32-byte Ed25519 public key, as 64 lowercase hex characters.
- **ALPN:** `/peerdrop/2`. A peer that also speaks another version offers both names. There is no downgrade inside a connection.
- **Streams:** control streams are QUIC bidirectional streams, data streams are QUIC unidirectional streams on the same connection.
- **Flow control:** on QUIC stacks that end the connection when one stream accumulates more than 1,024 reorder gaps (such as `noq`), a receiver SHOULD cap each stream's receive window at 2 MiB so a single stream's loss bursts cannot reach that disconnect limit. On QUIC stacks without a 1,024-gap disconnect limit, a receiver MAY grant larger per-stream receive windows (for example sized to the link's bandwidth-delay product). In all cases, the connection's aggregate send and receive windows SHOULD scale with `max_concurrent_streams` — and with `max_concurrent_transfers` when `multi_transfer` is negotiated — so that the connection window holds the per-stream windows of all concurrent data streams that the effective limits allow and a file waiting on a slow disk does not stall sibling streams or transfers.
- **Keep-alive:** §3.4 allows waits of up to 11 minutes for a person to answer, 5 minutes while hashing existing bytes, and open idle periods in a persistent session (§4.2). A peer SHOULD enable QUIC keep-alives (for example every 10 s) and set an idle timeout longer than that interval, so NAT bindings and default transport idle limits (often 30 s) do not drop a waiting connection.
- **Opening a stream sends nothing.** The other side sees a stream once its first byte arrives, so the opener always speaks first.

## 3. Control messages

### 3.1 Framing

```text
length: u32, big-endian, 4 bytes | payload: `length` bytes of UTF-8 JSON
```

The reader checks `length` **before** it allocates or reads the payload. A larger value is malformed. The limit in force is:

| When | Largest `length` |
| --- | --- |
| `probe`, `profile`, `refused`, `hello`, and the `decline` of a `hello` | 4,096 bytes |
| While one of `offer`, `accept`, `complete`, `delivery_status`, or `x-preview_data` (§11.5), is a legal next message | Effective `max_list_bytes` |
| Otherwise | Effective `max_control_bytes` |

After parsing, a message that is not one of those five and is longer than effective `max_control_bytes` is malformed.

### 3.2 JSON rules

1. The payload is exactly one JSON object, without a byte order mark. Strings hold no lone surrogates.
2. `type` names the message. Field names use `snake_case`.
3. **Unknown fields are ignored.** A field that this document defines MUST NOT appear twice in one object.
4. **Optional fields:** `null` means the same as leaving the field out, everywhere. `null` in a required field is malformed.
5. **Integers** are from `0` to `9007199254740991` (2^53 - 1), written with digits only: `5.0`, `5e0` and `-0` are malformed. Only the binary header of §7.1 uses wider numbers.
6. **Ids** (`transfer_id`, `delivery_id`, item ids) are 1 to 64 characters of `A-Z a-z 0-9 _ -`.
7. **Digests** are 64 lowercase hex characters.
8. **Codes** (`reason`, `status`, `state`, `phase`, and the `kind` of an item) are 1 to 64 characters of `a-z 0-9 _ -`. Any other form is malformed. A sender uses only the codes listed here. A receiver that meets an unknown code reads it as the fallback that its table names. An unknown `kind` has no fallback: the receiver leaves the item out (§6.1).
9. **Bounds for every field**, also one that the reader does not know. A sender MUST NOT nest objects and arrays more than 64 levels deep, where the message itself is the first level. It MUST NOT send a number that is too large for a finite 64-bit floating-point value (IEEE 754 binary64), such as `1e999`. A reader MAY read a message that breaks this as malformed.

### 3.3 Malformed messages

A message is malformed if it breaks §3.1, §3.2, the schema, or a rule that this document calls malformed, or if it is not legal at that moment (§4.2, §6.2). An unknown `type` is malformed.

The reader MUST NOT act on a malformed message or answer it. On control stream 0 it closes the connection with code `1`. On any other control stream it resets that stream with code `1`; that ends this one transfer, and no other.

Two things look wrong but are **not** malformed: an item `path` that breaks §6.3 (only that item is left out), and an `auth` whose strings have the wrong form (the answer is `"token_invalid"`).

### 3.4 Deadlines

Every wait needs an end. These are separate clocks; one does not reset another.

| Wait | Recommended |
| --- | --- |
| Connection open to `hello`, and any control stream open to its first message | 30 s |
| In a single session (§4.2), the `hello`s, a `decline` or a `delivery_status` to the next operation | 30 s |
| `offer` to `accept` or `decline`, or `fetch` to `offer` or `decline`: a person decides. The side of that person then answers `"no_answer"` (§6.4) | 10 min |
| The same, for the side that waits for this answer. It is longer, so that `"no_answer"` still arrives | 11 min |
| Hashing of existing bytes on either side, while that side sends no `progress` about it | 5 min |
| The same, once it sent one: no `progress` that shows more `bytes_verified` than before | 60 s for the file sender, whose stream is due; 5 min for the receiver, before `accept` |
| Data that should arrive but does not, also the header of an open data stream (§7.6), and the next page of an offer or its `manifest_ack` (§6.5) | 60 s |
| No change in any item, whatever `progress` says | 10 min |
| `cancel` or `pause` to `complete` | 15 s |

Sending or receiving more bytes of the same file counts as a change. One clock covers all items in the transfer. A `progress` message alone does not restart it.

A data stream can open long before its header is there: QUIC opens it when a later stream arrives, and sends a lost header again only after growing waits. A receiver that stops the stream too early loses a file that was still on its way. A header that is late stops only its own stream, not the transfer.

After the data deadline, a receiver settles the items that wait as `"not_received"` and sends `complete`.

A persistent session has no such limit between operations. Either peer MAY end it when nothing runs, as rule 4 of a persistent session says (§4.2).

### 3.5 Close codes

| Code | Name | Use |
| --- | --- | --- |
| `0` | done | Normal end, also after a decline or a deadline of §3.4, and for streams stopped by `cancel` or `pause` |
| `1` | protocol_error | Something was malformed |

They are the QUIC application codes for closing a connection, resetting a stream, or asking the other side to stop one. Other codes read as `1`. **A code proves nothing about files.** Only `complete` and `delivery_status` do.

## 4. Session

### 4.1 `hello`

The first message on control stream 0, once from each side. The initiator sends first and waits. It MUST NOT send anything else before the acceptor's `hello` arrives.

```json
{
  "type": "hello",
  "protocol": 2,
  "app": "peerdrop-cli",
  "app_version": "2.0.0",
  "device_name": "build-box",
  "device_kind": "cli",
  "capabilities": ["fetch", "token"],
  "limits": {
    "max_control_bytes": 65536,
    "max_list_bytes": 2097152,
    "max_items_per_page": 10000,
    "max_total_items": 250000,
    "max_concurrent_streams": 4,
    "max_path_bytes": 1024,
    "max_file_bytes": null
  },
  "route_policy": "auto",
  "challenge": "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
}
```

| Field | Required | Rule |
| --- | --- | --- |
| `protocol` | Yes | `2`. Another value is malformed |
| `capabilities` | Yes | At most 64 strings of 1 to 64 characters: all that this peer implements, for either role. Order and repeats mean nothing |
| `limits` | Yes | §4.5 |
| `route_policy` | Yes | §5 |
| `challenge` | With `token` | 32 fresh random bytes as hex. Made new for every session (§8.3) |
| `app`, `app_version`, `device_name`, `device_kind` | No | Labels for people, at most 64 characters for `device_kind` and 256 each for the others. Untrusted: show them apart from the fingerprint (§8.1), without control characters, and cut to fit |

`device_kind` is `desktop`, `phone`, `tablet`, `web`, `cli`, `service` or `other`. Anything else reads as `other`.

**Labels are private.** An acceptor MUST leave all four out, unless it would also answer this peer's `probe` with `profile` (§10.2). In a pairing (§11.3) or a meeting by code (§11.2), **both** sides MUST leave them out of their `hello`s. Paired devices learn them from `x-pair` later.

The acceptor MAY answer `hello` with `decline` in place of its own `hello`: `"route_policy"`, `"busy"`, `"unauthorized"` or `"unsupported"`. The initiator then closes.

### 4.2 Streams and order

A session runs in one of two ways. Both peers know which after the two `hello`s.

**Single** (`multi_transfer` is not in both lists). Everything happens on control stream 0:

1. After the `hello`s, only the initiator starts operations: `offer`, `fetch` or `delivery_check`, one at a time.
2. After a `decline` or a `delivery_status`, it MAY start another one.
3. After an `accept`, the session ends with that transfer. The same holds for a `complete` that answers an `offer` at once (§9.4). The **file sender** closes the connection with code `0` once it has `complete`. The receiver waits for that close, at most 15 s.
4. Any other control stream is reset with code `1`.

**Persistent** (`multi_transfer` is in both lists):

1. Control stream 0 carries the two `hello`s, then the messages of an experiment of §11 if one runs, and then nothing. It stays open as long as the session. A further message on it is malformed.
2. Either peer starts an operation by opening a new control stream. Its first message is `offer`, `fetch` or `delivery_check`, or the message of an app's own experiment (§11.7). One stream carries **one** operation, also when it is declined. Then both sides finish the stream, and nobody closes the connection.
3. Each peer has at most effective `max_concurrent_transfers` unfinished operations that **it** opened. More than that is a protocol error on the new stream. An operation is unfinished until its opener has read the end of the other side's stream. So the other side counts it as over **before** it finishes, and the opener waits for that end before it opens one in its place.
4. A peer that wants to end the session starts nothing new, waits until the operations that it opened are over, and finishes its side of stream 0. The other does the same when it reads that end. A peer that is ending the session, or that takes nothing over it, answers an operation that still comes with `decline` and `"busy"`, and a `delivery_check` with what it knows, or `unknown`. When both sides are finished and no operation runs, the initiator closes with code `0`. It need not wait longer than 5 s for the other side's end once nothing runs.
5. Losing one control stream ends only its transfer. Losing stream 0, or the connection, ends them all.
6. What the session was let in for counts once, not per operation: after a spoken code (§11.2), only the first `offer` is invited by it.

**A peer MAY bound the operations of one session**, because each one can cost a question to a person or a look at the disk. At its bound it ends the session, in a persistent one as rule 4 says. The Rust library and the Python peer end a session after 64 operations that came to nothing, and a persistent one also after 10,000 operations.

**More files while a transfer runs** go in another `offer`, on a control stream of their own. That is a transfer like any other: it needs its own answer and its own proof (§8.3), and has its own `delivery_id` and results. Nothing on the wire ties it to the first one. An app that shows them as one group does that by itself.

**One transfer must not hold up another.** A receiver hands each data stream to its transfer (§7.1) without waiting for that transfer to read it, and gives the connection a window that holds the window of every data stream that may be open (§2.2).

In both ways, an operation's opener keeps its sending side open until the operation ends. A control stream that ends earlier is a lost connection for that transfer.

**`transfer_id` is unique in a session.** The opener of an operation chooses it, at random (UUIDv7, or 128 random bits). An `offer` or `fetch` that reuses the id of any earlier operation of the session, from either side, is malformed. Operations that still run are not touched. An `offer` that answers a `fetch` carries the `fetch`'s id.

### 4.3 Capabilities

This is the whole v2.0 registry. A capability is **negotiated** if both lists hold it.

| Capability | Adds | If it is not negotiated |
| --- | --- | --- |
| `multi_transfer` | Several operations over one connection, from both sides (§4.2) | One transfer, then the connection closes |
| `pause` | `pause`, and `item_ids` in `cancel` (§6.6, §6.7) | Stop sending and keep partial files on your own. `cancel` is for the whole transfer. To stop some items only, the file sender ends their streams early (§7.6); the receiver stops reading theirs, and `complete` says `"paused"` or `"cancelled"`. To pause everything, close the connection |
| `bao_ranges` | `ranges`, `range_request` and data streams with mode 1 (§7.4) | Whole files, or the rest of a file after a prefix check (§7.2) |
| `paged_manifest` | Offers and results over several frames (§6.5) | Everything fits one frame and `max_items_per_page`, or is split over several deliveries |
| `token` | Access by capability token (§8.2) | A holder stops before `offer` or `fetch` (§4.4) |
| `fetch` | The initiator of an operation asks for files (§6.9) | A peer that wants to fetch stops and says that this share cannot be opened |
| `delivery` | `delivery_check` (§9.5) | The sender shows "unconfirmed" and warns about a second copy |

A peer MUST NOT send a message or field of a capability that is not negotiated. The receiver does not ignore one, because the rest would then mean something else: a `cancel` of one item would stop them all.

- `auth` in an `offer`, or in a `fetch` where `fetch` is negotiated: `decline` with `"token_invalid"`. **It is never read as a request without `auth`.**
- `manifest`, `page_index`, `first_item`, `snapshot_blake3`, `total_pages`, `item_ids` and `ranges`: malformed. So is a message type of that capability.

**A peer announces what it can do now.** One that keeps no parts of files, such as a page that hands them to the browser's downloads, MUST NOT announce `pause` or `bao_ranges`: both promise that what arrived is there for the next attempt.

A minimal peer checks for these fields too. In `hello`, `challenge` and `max_concurrent_transfers` without their capability are ignored, but a value that the schema forbids is still malformed.

### 4.4 Fail closed, and experiments

**A missing feature never weakens a request.** If an operation needs a token, a destination, confidentiality or a route policy and the peer cannot honour it, the caller MUST stop **before** it sends `offer` or `fetch`, and tell its user why. It MUST NOT send the operation without the requirement. A `decline` is no reason to try again without it either.

**Experiments** use capability strings that start with `x-`. They are not part of v2.0, stay off unless a person, or an app for its people (§11), turns them on, and never change how a peer without them behaves. Message types of an experiment start with `x-` too, as does a field that it adds to a message of this document, and both need that capability to be negotiated. Fields inside an `x-` message need no such start. The names in §11 are reserved. All other strings without `x-` are reserved for later versions of this document. A peer ignores strings it does not know. A peer that does not implement an experiment applies the core rules to what it adds: it ignores an unknown field (§3.2), leaves out an item of an unknown kind (§6.1), and reads an unknown message `type` as malformed (§3.3). Only a peer that implements the experiment reads its fields and kinds as malformed when the capability is not negotiated (§4.3).

### 4.5 Limits

Each peer states what it can take. The **effective limit** is the smaller of the two values, and binds both peers in both directions.

| Limit | Bounds | Floor | Ceiling | Required |
| --- | --- | --- | --- | --- |
| `max_control_bytes` | Frames without an item list (§3.1) | 4,096 | 65,536 | Yes |
| `max_list_bytes` | `offer`, `accept`, `complete` and `delivery_status` frames | 65,536 | 2,097,152 | Yes |
| `max_items_per_page` | Items in one frame | 1 | 10,000 | Yes |
| `max_total_items` | Items in one transfer, over all its pages or in one frame. Without `paged_manifest`, `max_items_per_page` is the limit | 1 | 250,000 | Yes |
| `max_concurrent_streams` | Open data streams of one transfer | 1 | 64 | Yes |
| `max_concurrent_transfers` | Unfinished operations that one peer opened | 1 | 16 | With `multi_transfer` |
| `max_path_bytes` | One item path, in UTF-8 bytes | 255 | 1,024 | Yes |
| `max_file_bytes` | One file | 1 | 2^53 - 1 | No |
| `max_transfer_bytes` | All files of one transfer | 1 | 2^53 - 1 | No |

- A value below the floor (so also `0`) or above the ceiling makes the `hello` malformed. So does a required limit that is missing or `null`.
- For the two optional caps, `null` or leaving out means "no cap that I tell you". If one peer gives a value, that value is the effective limit. A peer MUST NOT put its free disk space there.
- A message that breaks an effective frame or count limit is malformed. With `paged_manifest`, that includes an offer in one frame, without a `manifest`, that has more than `max_total_items`. A `manifest` that declares more gets `"too_large"` (§6.5). A file or transfer over its byte cap is not: the sender MUST NOT offer it, and a receiver declines with `"too_large"` or leaves the item out.
- **The Bao chunk group is fixed at 16 KiB** (chunk log 4). It is not a limit and not negotiated.

## 5. Route policy

### 5.1 The four policies

A route policy says which paths a peer allows. Every user of a peer gets `auto` unless they choose another.

| Policy | Public lookup | Signalling by relay | Direct paths | File bytes by relay |
| --- | --- | --- | --- | --- |
| `auto` | Public and private | Public and private | Any | Public and private |
| `direct_only` | Public and private | Public and private | Any | **None** |
| `local_only` | **None** | **None** | Local network only | **None** |
| `private_only` | Private only | Private only | Any | Private only |

The columns are four separate permissions: `public_lookup`, `signaling_relay`, `direct_paths` and `payload_relay`.

- **Lookup** is asking a service on the network where a peer is: DNS, pkarr or the DHT. mDNS on the local network, and addresses inside a link, are not lookup and are always allowed. Resolving an `h=` name (§10.1) with DNS is lookup.
- **Private** means a relay or lookup service that this peer's owner put on its list. Everything else is public. Each peer judges by its own list. A list may hold relays, pkarr servers, DNS servers, and the DHT if the owner accepts that strangers run it.
- A relay that a peer took from a list of volunteer relays (§11.8) is public, and fetching that list is lookup.
- **Local network** is defined in §9.1.
- A policy **permits**. It does not require that a permitted path is used. A `direct_only` peer without any relay obeys its policy.

**Enforcement starts before dialling.** A peer MUST apply its own policy before it creates its endpoint, publishes or looks up an address, resolves a name, or dials. The other peer's `hello` can only restrict further.

**A peer that cannot enforce a policy MUST refuse it**, locally and before it dials, rather than accept it and watch for a breach. That is common: a browser always uses a relay, so it refuses `direct_only` and `local_only`.

**`direct_only` is enforced by the transport.** No file byte may be queued for, or retransmitted over, a relay. A callback that reports a relay path and then pauses is too late. With current iroh, the only way is an endpoint without relay transport. It can then reach a peer on the local network, over IPv6, at a mapped port or at a known address, but it cannot punch through two NATs. Say so in the error. A peer that asks a public lookup service need not publish its own IP addresses there.

**`local_only` also covers what the transport does by itself.** The endpoint MUST bind to the addresses of its local networks (§9.1) and to loopback only, send to no address outside those networks, and map no ports. It ignores a connection attempt from outside, without an answer, and closes a connection that gets a path outside. On another network it needs other sockets: with current iroh, a new endpoint, with the same identity and the same delivery records. Binding to an address is not enough where the system may send from it by any interface, as Linux does: once the network is gone, a VPN that leads to the same address would take the packets. There the socket MUST be kept to its interface too.

**`private_only` leaves nothing public to fall back on.** The endpoint MUST be set up without any public relay or lookup service, not with these as a second choice. These rules hold too:

- A relay that a link, a lookup service or mDNS names is dialled only if it is on the list. A transport may dial any relay that it is given: filter before it gets one.
- DNS servers on the list replace those of the system, for the names of relays and lookup servers too. Without one, an `h=` name is not resolved, and only the owner's own servers are looked up in the system's DNS. No other DNS server is asked when these do not answer.
- When nothing on the list answers and no direct path works, the attempt fails. It MUST NOT widen the policy.

Two `private_only` peers that share no relay can still meet on a direct path.

### 5.2 Two peers

The session allows what both policies allow, column by column. This is the result for every pair, in either order. "Control" is where the connection may be. "File bytes" is where data streams may be.

| One | Other | Control | File bytes |
| --- | --- | --- | --- |
| `auto` | `auto` | Any direct, any relay | Any direct, any relay |
| `auto` | `direct_only` | Any direct, any relay | Any direct |
| `auto` | `local_only` | Local direct | Local direct |
| `auto` | `private_only` | Any direct, private relay | Any direct, private relay |
| `direct_only` | `direct_only` | Any direct, any relay | Any direct |
| `direct_only` | `local_only` | Local direct | Local direct |
| `direct_only` | `private_only` | Any direct, private relay | Any direct |
| `local_only` | `local_only` | Local direct | Local direct |
| `local_only` | `private_only` | Local direct | Local direct |
| `private_only` | `private_only` | Any direct, private relay | Any direct, private relay |

No pair is empty in itself. `local_only` with `private_only` leaves one thing: a direct path on the local network, with no relay, not even a private one.

**When no allowed path exists**, the session fails closed:

1. At `hello`: if the connection runs on a path that "Control" does not allow and no allowed path appears within 10 s, the acceptor answers `decline` with `"route_policy"`. An initiator that finds this after both `hello`s closes with code `0`.
2. The file sender opens no data stream before an allowed path for file bytes exists. The wait is bounded (recommended: 30 s). A receiver SHOULD check before it asks a person, and decline with `"route_policy"`.
3. During a transfer, a peer that loses its last allowed path stops file bytes **at once**, keeps its partial files, and sends `pause` with `"route_policy"` if it may still use the control path and `pause` is negotiated. Otherwise it says nothing and closes. A connection without any path at that moment has not lost its last allowed one: iroh lists none for some milliseconds while it changes from one path to another, and QUIC ends the connection if none follows. A transport without any other path cannot leak, so such a loss may first show as silence (§3.4). Under a policy pair that allows local direct paths only, a path can also be lost without any change to it, because this device left the network that it runs on. A peer looks for that during the whole transfer (recommended: every 100 ms). A peer whose own policy is wider has sockets that follow any route, so some encrypted bytes may take the other network until it looks again. Only a peer that is `local_only` itself is sure that none does.

A peer that sends `direct_only` or `local_only` in its `hello` promises that its own transport enforces it. A connection has two ends, so that also keeps the other side's bytes off a relay. A peer that does not rely on this promise, and cannot enforce the policy itself, answers `decline` with `"route_policy"`. `private_only` is no such promise: its relays may be public to the other peer. So a peer whose transport can use relays that are not on its own list declines `private_only`, and one without any relay can always accept it.

## 6. Transfers

### 6.1 `offer`

The file sender names what it has.

```json
{
  "type": "offer",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "delivery_id": "holiday-2026",
  "items": [
    {
      "id": "1",
      "kind": "file",
      "path": "holiday/beach.jpg",
      "size": 52428800,
      "modified_ms": 1797080000000,
      "mime": "image/jpeg",
      "blake3": "ea8f163db38682925e4491c5e58d4bb3506ef8c14eb78a86e908c5624a67200f"
    },
    { "id": "2", "kind": "dir", "path": "holiday/empty" },
    { "id": "3", "kind": "file", "path": "holiday/log.txt", "seekable": false }
  ]
}
```

| Field | Required | Rule |
| --- | --- | --- |
| `transfer_id` | Yes | New for every attempt (§4.2) |
| `delivery_id` | No | The same for every attempt at one delivery (§9.4). Left out, it equals `transfer_id` |
| `auth` | No | Token proof (§8.3) |
| `items` | Yes | 1 to effective `max_items_per_page`, with different ids. With `paged_manifest` negotiated, also at most effective `max_total_items` (§4.5) |
| `manifest`, `page_index`, `first_item` | With pages | §6.5 |

| Item field | Required | Rule |
| --- | --- | --- |
| `id` | Yes | Names the item in this delivery, the same in every attempt. It is not the path, and no one may derive a path from it |
| `kind` | Yes | `"file"` or `"dir"`. A receiver leaves out an item of another kind, such as `"socket"`. A value that has not the form of a code (§3.2), such as `"File"`, is malformed |
| `path` | Yes | §6.3 |
| `size` | No | Exact bytes of a file. Left out: the length is unknown (a pipe) |
| `seekable` | No | `false`: the sender can read this file only once, from the start. Default `true` with `size`. Without `size` it is always `false` |
| `modified_ms` | No | Last change, in milliseconds since 1970 UTC. Leave out if before 1970 UTC, above `2^53 - 1`, or unknown |
| `mime` | No | A hint, at most 256 characters. Never a reason to open a file |
| `blake3` | No | Digest of the whole file. Needed for `ranges` (§7.4) |

Fields of files mean nothing on a `dir`. A `dir` item keeps a directory that is empty, or its time; other directories follow from the paths. **Text is sent as a small UTF-8 file.** There is no text item.

Two items with one `id` are malformed.

### 6.2 What may come next

After `offer`, and for a paged offer after its last page, on the same control stream:

| State | File receiver may send | File sender may send |
| --- | --- | --- |
| **Offered**: no answer yet | `accept`, `decline`, `complete` (§9.4), `progress` | `cancel` for the whole transfer, `progress` |
| **Accepted** | `progress`, `range_request`, `pause`, `cancel`, `complete` | `progress`, `pause`, `cancel`; opens data streams |
| **Stopping**: a `pause` or `cancel` of the whole transfer was sent or read | `cancel` after a `pause`; `complete` | `cancel` after a `pause` |
| **Ended**: `decline` or the last page of `complete` was sent or read | – | – |

Messages cross on the way. So each side also takes, without complaint, what the other could send in the state **before**: a `cancel` after its own `complete`, a `progress` after its own `cancel`. It ignores them. Anything else out of order is malformed. A message whose `transfer_id` is not that of its control stream's operation is malformed.

### 6.3 Paths

A path is relative, with `/` between its parts, in UTF-8 as the sender's system has it. The sender MUST NOT change names to suit the receiver. A source name that is not Unicode (bytes that are not UTF-8, or half a surrogate pair on Windows) is reported to the sender's user and not offered. It is never repaired or dropped in silence.

**Two chosen files or folders with one name**, such as two `photos`, need different paths. The sender gives all but the first a number before the extension, `photos (2)`, and passes over a name that is chosen too. The first is the one whose full local path sorts first, so a retry gives the same names in whatever order they were chosen. This is the only change a sender makes. `id` stays apart from all this: whatever a sender makes it from, it is the same in every attempt and different for every item.

A receiver MUST NOT write to a path that:

1. is empty, or longer than effective `max_path_bytes`
2. holds a control character (`0x00` to `0x1F`, `0x7F`) or `\`
3. starts or ends with `/`, or has an empty, `.` or `..` part
4. starts with a drive, such as `C:`

It leaves such an item out of `accept`, and the result is `"skipped"`. Names that only this receiver cannot hold (`CON`, `a:b`, a final dot on Windows, a path that becomes too long at its destination) are its own matter: it saves the item under another name, leaves it out, or reports it as `"not_saved"`.

The length that counts is that of the final path, with the destination, as other programs on that system can open it: on Windows 259 UTF-16 units for a file and 247 for a folder, also if the receiver itself can write longer ones. Room for a number on a taken name counts too, so that the answer does not depend on which names exist.

**Within one offer**, over all its pages, two items with the same `path` bytes, or a `file` whose path is also a folder of another item, are the sender's mistake: `decline` with `"manifest_invalid"`. Paths that are different bytes but the same place for the receiver (`a.txt` and `A.TXT`, `é` in NFC and NFD) are not a mistake. The receiver saves the second under another name, or leaves it out. It never writes one over the other, also when an earlier attempt at the delivery saved the first one, and a person chose that files may be replaced. The same goes for a file `a` beside a file `A/b`. To compare names, a receiver folds them: canonical decomposition (NFD), then case. Folding too much costs only a number in a name.

### 6.4 `accept` and `decline`

```json
{
  "type": "accept",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "items": [{ "id": "1" }, { "id": "3" }]
}
```

`accept` lists the items that the receiver wants and still needs. The file sender sends those and no others, SHOULD keep their order, and MUST answer each accepted file with a data stream (§7). A `dir` needs no stream. Each entry is one of three requests:

| Entry | Asks for |
| --- | --- |
| `{ "id" }`, or `offset` `0` | The whole file |
| `{ "id", "offset", "prefix_blake3" }` | The rest of a file, if its start is still the same (§7.2) |
| `{ "id", "ranges" }` | Verified ranges (§7.4) |

Malformed: no items, an item twice, an item that was not offered, an `offset` above `0` without `prefix_blake3`, `ranges` together with `offset` or `prefix_blake3`, or `offset` or `ranges` where §7.2 or §7.4 forbids them.

An item that is left out gets no data. It is `"skipped"`, unless an earlier attempt finished it (§9.4). A receiver that wants nothing at all sends `decline`, or `complete` if it already has some of the items.

```json
{
  "type": "decline",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "reason": "user_declined"
}
```

`decline` refuses an `offer`, a page of it, a `fetch` or a `hello`. `reason` is required. `transfer_id` is left out only for a `hello`, and in a meeting by code (§11.2) or a pairing (§11.3).

| Reason | Meaning | Try again without a person? |
| --- | --- | --- |
| `"user_declined"` | A person said no | No |
| `"no_answer"` | The time to answer is over (§3.4), and no person said yes or no | No. Each try asks the person again |
| `"unauthorized"` | This peer may not do that here | No |
| `"token_invalid"` | The proof, or the token, is not good. Says nothing more (§8.3) | No |
| `"token_expired"` | The token was good, and its time is over | No |
| `"token_used_up"` | Its uses or its bytes are spent | No |
| `"delivery_conflict"` | This `delivery_id` stands for something else (§9.4) | No. Use a new one |
| `"manifest_invalid"` | The items contradict each other or the manifest (§6.3, §6.5) | No |
| `"route_policy"` | No path that both peers allow (§5.2) | When the network changes |
| `"busy"` | Not now | Yes, with growing waits |
| `"too_large"` | Over a cap of the receiver | No |
| `"storage_full"` | Not enough room | No |
| `"unsupported"` | The peer cannot do this, or can take none of the items | No |
| `"internal"` | Anything else. The fallback for an unknown code | No |

**No answer is not a no.** A peer whose person did not answer in time says `"no_answer"`, never `"user_declined"`. The other peer SHOULD tell its user that nobody answered yet, and MUST NOT treat it as a refusal, such as by no longer offering later files to that peer. It is no new capability: a peer from before this code reads it as `"internal"`, like every unknown one (§3.2), and the transfer ends in the same way. Such a peer also says `"user_declined"` itself when nobody answered, and nothing shows the difference.

**If several reasons apply to an offer**, the answer is the first of these:

1. `"token_invalid"`, `"token_expired"` or `"token_used_up"`, if its proof shows it
2. `"unauthorized"`. For a stranger it MAY come later, because it can take 6 s, or 15 s where no path is listed, to find out where it is (§9.1), but always before a person is asked
3. `"manifest_invalid"`. Of an offer in pages, only the last page may show it, so others can come before

The order of the rest is up to the receiver. `"busy"` and `"route_policy"` invite another try, so they SHOULD come after `"too_large"` and `"unsupported"`. A sender reads a reason as one that applies, not as the only one.

### 6.5 Paged manifests

Needs `paged_manifest`. An offer with more items or bytes than one frame holds is sent as pages. A sender MAY page a smaller offer too. Effective `max_total_items` bounds the whole.

**Canonical order.** The items of a paged offer are in strictly rising order of `id`, compared as bytes, over all pages. So a sender picks ids that sort, such as `000001`. This makes a repeated id impossible, and lets the receiver check the digest as the pages arrive.

**Pages.** Page 0 carries the manifest, `delivery_id` and `auth`. Later pages carry none of these.

```json
{
  "type": "offer",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "delivery_id": "album",
  "manifest": {
    "pages": 3,
    "total_items": 25000,
    "total_bytes": 73400320000,
    "snapshot_blake3": "ea8f163db38682925e4491c5e58d4bb3506ef8c14eb78a86e908c5624a67200f"
  },
  "page_index": 0,
  "first_item": 0,
  "items": [{ "id": "000001", "kind": "file", "path": "album/1.jpg", "size": 4096 }]
}
```

`page_index` counts from 0. `first_item` is the place of the page's first item in the canonical order, from 0. Pages do not overlap and leave no gap. Every `file` has a `size`, and `total_bytes` is the sum of them.

**Digest.** `snapshot_blake3` names the set of items. It does not depend on page size, field order or the way the sender walked its folders.

```text
snapshot_blake3 = BLAKE3(
  "peerdrop/snapshot/v2\0" || u64(total_items)
  || for each item in canonical order:
       lp(id) || lp(kind) || lp(path) || opt(size) || opt(modified_ms)
)
lp(x)  = length of x in bytes as u16 big-endian || x        (text as UTF-8)
u64(n) = 8 bytes, big-endian
opt(n) = 0x00 if the field is left out or null, else 0x01 || u64(n)
```

`blake3`, `mime` and `seekable` are not in the digest: a sender may learn a file's `blake3` between two attempts.

**Acknowledgement.** After it has checked and stored a page, the receiver answers:

```json
{
  "type": "manifest_ack",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "page_index": 0,
  "next_item": 10000
}
```

- `next_item` is how many items, from the first one, it holds now. For a later page it MUST be the end of this page. For page 0 it is the end of the page, or more when the receiver resumes a manifest (below). Any other `next_item`, or an ack that names another page than the next unacknowledged page in order, is malformed: the sender closes with code `1` (or resets that control stream with code `1` under `multi_transfer`, §3.3).
- **Page 0 is stop-and-wait.** The sender MUST send page 0 first and wait for its `manifest_ack` (or `decline`) before sending any later page, so manifest resume (`next_item`) and upfront rejections (`"too_large"`, `"busy"`, `"unauthorized"`, `"token_invalid"`) take effect before further pages cross the wire. If page 0's `manifest_ack` has `next_item` = `total_items`, there are no more pages and the state is **Offered**.
- **Pipelining later pages.** Once page 0's `manifest_ack` arrives, the sender starts from the page that holds item `next_item`, skipping any before it. For those remaining pages, the sender MAY either wait for each `manifest_ack` one by one (stop-and-wait, which remains 100% conformant) or pipeline subsequent pages in strictly ascending `page_index` order with a bounded window of unacknowledged pages in flight (recommended: 4 to 8 pages in flight). The receiver processes pages in stream order and MUST send one `manifest_ack` per received page in order (or `decline` on the first failing page). At `next_item` = `total_items` on the final page's `manifest_ack`, there are no more pages and the state is **Offered**.
- `page_index` names the page in this attempt. After an ack of page 0 that jumps ahead, the next page is not `page_index` + 1. Only the ack of page 0 may jump.
- **Resuming a manifest:** a receiver that holds items of the same `peer_id`, `delivery_id`, `snapshot_blake3` and `total_items` from an attempt that broke off MAY answer page 0 with a larger `next_item`. A page may then start before `next_item`, also because the page size changed; the receiver passes over the items it has. The manifest is still checked against the digest as a whole.
- `decline` is allowed in place of any `manifest_ack`, and `cancel` from the sender at any time. A `decline` may cross pipelined pages that are already in flight for the same `transfer_id`. After sending `decline` for a paged offer, the receiver MUST ignore any further non-initial offer pages (`page_index` > 0) for that `transfer_id` on the control stream (in a persistent session it finishes the control stream as usual). The sender stops sending further pages as soon as it reads `decline`.

**Check everything before you ask anyone.** The receiver checks all pages before it asks a person, reserves room or sends `accept`. It keeps pages in bounded temporary storage, not all in memory. On any of these it answers `decline` with `"manifest_invalid"`: ids out of order, a gap or a page out of turn, a file without `size`, more or fewer items, bytes or pages than declared, a path conflict (§6.3), or another digest. Declared totals over an effective limit are `"too_large"` at once, on page 0. A manifest that no peer could take is malformed instead: `pages` or `total_items` is `0`, or `total_items` is above the ceiling of 250,000 (§4.5).

**Results come in pages too.** If the offer had a `manifest`, every `accept`, `complete` and `delivery_status` for it carries `delivery_id`, `snapshot_blake3`, `page_index` and `total_pages`, also when there is one page. If it had none, they carry none of the last three. The page size is the receiver's choice, within the limits. Pages go out in order, from 0 to `total_pages - 1`, and all name the same `total_pages`. Between the pages of one answer only `progress` may come. Entries are in canonical order, without repeats over all pages. `page_index` MUST be below `total_pages`.

- The file sender MAY start data streams as soon as the `accept` page that names the item arrives.
- `complete` and `delivery_status` name **every** offered item exactly once over their pages. There is no default result. If a page is missing or breaks a rule, the results of the good pages before it still count. The sender knows nothing about the other items and shows them as unconfirmed.

### 6.6 `progress` and `pause`

**`progress`** is advice, from either side, and part of the baseline: every peer takes it and MAY ignore it.

```json
{
  "type": "progress",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "items": [{ "id": "1", "phase": "transferring", "bytes_done": 12582912, "bytes_verified": 8388608 }]
}
```

- At most 4 messages per second for one transfer, **not** per item.
- `items` lists 1 to 64 items whose numbers changed. Each has `id`, `phase` and `bytes_done`; `bytes_verified` is optional. `bytes_done` counts the file's bytes that the peer holds. `bytes_verified` counts those checked against a digest, or hashed so far in `"verifying_existing"`.
- The `phase` of an item is `"verifying_existing"`, `"transferring"` (the fallback), `"committing"` or `"paused"`.
- In place of `items`, `"phase": "waiting_consent"` beside `transfer_id` says that a person is being asked. No other value is allowed there. A `progress` with both `items` and this `phase`, or with neither, is malformed.

**`pause`** stops items and keeps what arrived. Either side sends it, once the transfer is accepted. Needs `pause`.

```json
{
  "type": "pause",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "item_ids": ["1"],
  "reason": "user_paused"
}
```

`reason` is required. It is `"user_paused"` (the fallback), `"route_policy"`, `"backgrounded"`, `"network_changing"` or `"storage_pressure"`.

**Selecting items**, for `pause` and `cancel` alike:

- Without `item_ids`, the message is for the whole transfer.
- `item_ids` names one or more offered items. `[]` is malformed. An id given twice counts once. An id that was not offered is malformed. An item that already has a result is passed over.
- The frame stays within effective `max_control_bytes`. For more ids, send more frames. Each acts by itself when it arrives.

**What happens:** the file sender stops those data streams (§7.6). The receiver keeps the verified partial files, and gives those items the result `"paused"`. An item that already entered the step that gives it its final name finishes as `"saved"`. The other items go on. When every item has a result, the receiver sends `complete`, and the transfer ends.

**There is no resume message.** To go on, start a new attempt with a new `transfer_id` and the same `delivery_id` (§9.4).

### 6.7 `cancel`

`cancel` stops items for good and deletes what arrived of them. Either side sends it, until `complete`. The whole-transfer form is part of the baseline. `item_ids` needs `pause` to be negotiated, and the transfer to be accepted.

```json
{
  "type": "cancel",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "reason": "user_cancelled"
}
```

`reason` is required. It is `"user_cancelled"`, `"timeout"` or `"internal"` (the fallback).

1. `cancel` wins over `pause`: a paused item that is then cancelled is `"cancelled"`, and its partial file is deleted.
2. **It never removes a saved item**, and never interrupts the step that gives a file its final name. The receiver waits for that step, and the item is `"saved"`.
3. The receiver decides the result, whichever side cancelled. If it had sent `accept`, it answers with `complete`: saved items are `"saved"`, the rest `"cancelled"`.
4. If it had not sent `accept`, it drops the offer and answers nothing. The file sender's `cancel` takes effect at once. It keeps the control stream until the receiver ends its side, or for 1 s. If an `accept` crosses the `cancel`, rule 3 applies.
5. After `accept`, a file sender MUST NOT tell its user "cancelled" before `complete` arrives. It waits up to 15 s. With no answer, items that it sent in full are unconfirmed, and the rest are cancelled.
6. A `cancel` that arrives after `complete` was sent changes no result.
7. A file **receiver** that no longer wants an offer it has not answered sends `decline`, not `cancel`.
8. **A `cancel` with `item_ids` is final for the delivery** (§9.4): otherwise the next retry would bring the item back. The receiver never takes it again under this `delivery_id`. After a `cancel` of the whole transfer, a retry may bring every item that is not saved.

### 6.8 `complete` and results

The receiver sends `complete` when every offered item has a result. After `accept` it MUST do so, unless the connection is lost.

```json
{
  "type": "complete",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "items": [
    { "id": "1", "status": "saved" },
    { "id": "2", "status": "skipped" },
    { "id": "3", "status": "failed", "reason": "storage_full" }
  ]
}
```

It names every offered item exactly once. A missing, repeated or foreign item is malformed. In a paged result, §6.5 says the same over all pages. Without pages, the sender offers only what leaves room for the longest `complete`, with every item `"failed"` as `"hash_mismatch"`, in effective `max_list_bytes`. A receiver MAY decline more with `"too_large"`.

| `status` | Meaning |
| --- | --- |
| `"saved"` | The item passed every check, has its final name, and its bytes are in durable storage |
| `"received"` | Every byte arrived and passed the checks, but the receiver cannot see the save, such as a browser download |
| `"paused"` | Stopped by `pause`. The receiver kept what it can use. Every peer knows this status, also one without `pause`: the receiver may have stopped the item on its own |
| `"skipped"` | The receiver left the item out on purpose |
| `"cancelled"` | Stopped by `cancel` before it was saved |
| `"failed"` | Not saved. `reason` is required. The fallback for an unknown status, which may come without a `reason`: read that as `"not_saved"` |
| `"unknown"` | Only in `delivery_status` (§9.5): the receiver cannot prove what happened. Malformed in `complete` |

| `reason` of a failure | Meaning | The sender tries again by itself |
| --- | --- | --- |
| `"not_received"` | The bytes did not all arrive | Yes, if its source is the same |
| `"hash_mismatch"` | The bytes are not those of the digest | Once, from the start |
| `"storage_full"` | No room | No |
| `"too_large"` | Over a cap of the receiver | No |
| `"not_saved"` | Any other reason. The fallback | No |

**In a browser**, `"saved"` needs storage that the page controls: the origin private file system (OPFS), or a File System Access file that was closed without an error. A download that was handed to the browser is `"received"`, never `"saved"`. A browser may still delete what a page stored, for example when a private window closes. A page that cannot tell this in advance MAY say `"saved"`, and SHOULD tell its person when the browser did not promise to keep the files.

**What the results do not say.** No message holds a local path, the name an item was saved under, or a system error. A receiver MUST NOT tell the sender that an item was renamed, replaced a file, or was skipped because a file existed, unless its user turned that on: a token that may only send could otherwise find out which names exist. The wire shows plain `"saved"` or `"skipped"`.

**What a sender may claim**, item by item:

| The sender knows | It may say |
| --- | --- |
| `"saved"`, in `complete` or `delivery_status` | Delivered |
| `"received"` | Received, but not that it was saved |
| It sent the whole item after `accept`, and has no result | **Unconfirmed** |
| It did not send the whole item, and has no result | Not delivered |

`unconfirmed` is the sender's own conclusion from missing proof. It is never a `status` on the wire; there it is malformed. A `dir` counts as sent in full once `accept` arrives.

A file accepted with `ranges` (§7.4) counts as sent in full once this attempt sent every one of its groups, each in a range that went out whole. The receiver asks for ranges a few at a time, so the groups that it never asked for tell nothing: it may hold them, or it may not have asked yet. So a file that resumes in ranges, and has no result, is **not delivered**, even if the receiver held the rest. Its retry carries the same `delivery_id`, and the receiver answers it from its record (§9.4). Only an item that is `"unknown"` after a crash of the receiver (§9.3) may then arrive twice, as rule 5 of §9.4 says.

### 6.9 `fetch`

Needs `fetch`. The file receiver starts the operation, for example from a link with `m=pull`.

```json
{
  "type": "fetch",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc"
}
```

The other peer checks `auth`, or finds what it shares openly, and answers with an `offer` that has the **same** `transfer_id`, or with `decline`: `"unauthorized"` if it shares nothing without a token. No file name, size or count goes out before that check. `progress` with `"waiting_consent"` may come before the answer. From the `offer` on, everything is as above.

- `delivery_id` is optional and continues an earlier delivery (§9.4). The `offer` then names that delivery, or a new one if the sender does not know it, or if any item was changed, added or removed. A token pays for a new one again (§8.4). The sender remembers a delivery from its `offer` on, not only from `accept`, so that a lost `offer` can be made again. A receiver that asked for one delivery and is offered another MUST ask its person, because it may already have these files. Until the person agrees, it answers with `decline` and `"user_declined"`, and takes nothing.
- The proof in `fetch` covers the `offer` that answers it. That `offer` has no `auth`; one that has it is malformed.
- A receiver that gives up before the `offer` has no transfer yet that a `cancel` could name. In a single session it closes the connection with code `0`. In a persistent one it finishes its side of this control stream, and the rest of the session goes on. The other side then drops the request, and what it asked its person, and finishes its side too. An `offer` that crossed is one that nobody answered.
- After a `decline` from either side, the receiver may send another `fetch`, with a new `transfer_id` and a new proof.
- **If you know v1:** text has no field of its own in an `offer`, so a shared text is offered as a small file. A use is spent on `accept`, not on the `offer`, and `max_total_bytes` counts only the items that the receiver accepts. A delivery belongs to the share, so two tokens of one share go on with each other's deliveries for the same holder.

## 7. Data streams

The file sender opens the data streams of a transfer, at most effective `max_concurrent_streams` at a time. It SHOULD start them in the order of `accept` (§6.4), with one exception: when large files would take the last free stream, a sender MAY give it to the next small file or small range instead, so that a few large files do not hold up the rest. The Rust peer calls a file or range small up to 4 MiB.

### 7.1 Header

Every data stream starts with this header. Numbers are big-endian.

| Offset | Size | Field | Rule |
| --- | --- | --- | --- |
| 0 | 4 | `magic` | ASCII `PDD2` (`50 44 44 32`) |
| 4 | 1 | `mode` | `0` whole file or its rest, `1` Bao range. `2` is a small-file batch, only with `x-small-batch` (§11.9) |
| 5 | 1 | `flags` | `0`. `1` is a zstd body in mode 0, only with `x-compress-zstd` (§11.6) |
| 6 | 2 | `tid_len` | 1 to 64 |
| 8 | `tid_len` = T | `transfer_id` | As in §3.2 |
| 8 + T | 2 | `iid_len` | 1 to 64 |
| 10 + T | `iid_len` = I | `item_id` | As in §3.2 (in mode 2, a batch identifier; §11.9) |
| 10 + T + I | 8 | `offset` | Where in the file this stream begins (`0` in mode 2) |
| 18 + T + I | 8 | `body_len` | File bytes in this stream, without digests and proofs. `2^64 - 1`: unknown, until the stream ends (required in mode 2) |

The header is 26 + T + I bytes. This one is for item `1` of transfer `0194f1c2-8a7b-7e10-9c3d-123456789abc`, mode 0, offset 0, 5 bytes:

```text
50444432 00 00 0024 30313934663163322d386137622d376531302d396333642d313233343536373839616263
0001 31 0000000000000000 0000000000000005
```

A header is a **protocol error** for the whole connection (code `1`) if a field breaks its rule, if the stream ends inside it, if `offset + body_len` is over 2^53 - 1, if `body_len` is unknown and `offset` is not `0` or `mode` is `1`, if `mode` is `2` and `flags` is not `0` or `offset` is not `0` or `body_len` is not unknown (or `x-small-batch` is not negotiated), or if `mode` is `1` and `offset` is not a multiple of 16,384.

**One reader for the connection.** A receiver reads all incoming data streams in one place and hands each to its transfer by `transfer_id` and `item_id`. Two transfers never compete for the next stream. Streams come in any order. The reader bounds how many streams may wait with an unfinished header.

A good header that fits no accepted item, no open range, or an item that has a stream already: the receiver stops that stream with code `0` and drops its bytes. Nothing else changes.

### 7.2 Mode 0: a whole file, or its rest

```text
header | body_len file bytes | BLAKE3 of the whole file, 32 bytes | end of stream
```

The sender opens exactly one stream for each file that was accepted without `ranges`. It reads the file once, hashes as it goes, and adds the digest. So a file of any size, or a pipe, needs constant memory.

- **The digest is of the whole file**, from byte 0, also when `offset` is above 0.
- **`size` was offered:** `body_len` = `size - offset`.
- **`size` was not offered:** `offset` is `0` and `body_len` is `2^64 - 1`. The receiver holds back the last 32 bytes it has read. When the stream ends, they are the digest.

**The rest of a file.** This needs no capability, because the sender may always answer with the whole file. A receiver that kept a partial file asks with `offset` and `prefix_blake3`, the digest of **all** of the first `offset` bytes.

- `offset` is at most `size`. It may equal `size` if only the final check is missing. An `offset` above `0` is malformed for a `dir`, for a file without `size`, and with `"seekable": false`.
- The receiver computes `prefix_blake3` from the bytes on its disk at that moment. A digest saved earlier does not show later damage. The one exception is a file it has saved, where it asks for a proof and not for bytes (§9.4).
- It asks only with a partial file that came from this `peer_id`, `delivery_id` and item `id`, for the same target, or with a copy that §9.6 allows. Another peer's file would tell this one about it. It checks this with what it remembers of the delivery (§9.3). A partial file of a delivery that it forgot is not used.
- The sender hashes the first `offset` bytes of its file. If the digests match, it sends from `offset`. If not, or if it does not support this, it sends from `0`. The receiver goes by the `offset` in the header: the one it asked for, or `0`, which means that it throws its partial file away.

### 7.3 Checking mode 0

| What the receiver finds | Result |
| --- | --- |
| `offset` is neither `0` nor the one it asked for | `"not_received"`, before any byte is written |
| `body_len` is not what §7.2 says | `"not_received"`, before any byte is written |
| The stream ends early, is reset, or goes on after the digest | `"not_received"` |
| The file's digest is not the 32 bytes at the end, or not the offered `blake3` | `"hash_mismatch"`. The partial file is deleted |
| A file that it asked to prove (§9.4) has another digest | `"hash_mismatch"`. What was saved stays |
| All good | The file gets its final name, then `"saved"` or `"received"` |

Until then the file keeps a temporary name. A receiver that cannot hold it back, such as a browser that pipes into a download, makes the download fail.

An unknown length that is cut short has a wrong digest, so the receiver says `"hash_mismatch"`. A sender that stopped such a stream itself reads that as `"not_received"`.

### 7.4 Asking for ranges

Needs `bao_ranges`. Any part of a file can be fetched and checked by itself, if the offer gave the file's `size` and `blake3`. The BLAKE3 digest is the root of a hash tree, and each range carries the hashes that tie it to that root.

A file is cut into **chunk groups** of 16,384 bytes. A file has `G = max(1, ceil(size / 16384))` groups. The last can be shorter. An empty file has one group of 0 bytes.

The receiver asks for ranges in `accept`, and for more of them later:

```json
{
  "type": "range_request",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "item_id": "1",
  "ranges": [[0, 64], [100, 101]]
}
```

- A range is `[start, end)` in chunk groups: `start < end <= G`. The ranges of one message are sorted and do not overlap; they may touch. 1 to 1,024 ranges. Anything else is malformed. The file sender MUST check this before it calls a Bao library: some answer a range past the end with the last chunk.
- `ranges` is malformed for a `dir`, and for an item without `size` or `blake3` or with `"seekable": false`. So is `range_request` for an item that was not accepted with `ranges`, or that has a result.
- A `range_request` can cross a `pause` or `cancel` of its item. The sender then ignores it.
- **The sender opens one stream per range**, with `mode` `1`, `offset` = `start * 16384` and `body_len` = `min(end * 16384, size) - offset`. The receiver thus decides how a file is split over streams. Ranges wait in order when `max_concurrent_streams` is reached, except that a small one may take the last free stream (§7).
- The receiver may ask again for a range that did not arrive or did not verify. After two failures of one range it gives the item up.
- The receiver SHOULD NOT have more than 1,024 ranges of one item open. The sender MAY close the connection with code `1` above twice that number.

**Which way to recover:**

| The receiver has | It asks for |
| --- | --- |
| Nothing | The whole file in mode 0, or ranges if `blake3` was offered |
| A partial file, and no digest of the whole file exists yet | `offset` and `prefix_blake3` (§7.2) |
| A partial or damaged file, and `blake3` was offered | Only the ranges that are missing or damaged |

A sender that has read a file to its end knows its digest, and SHOULD give `blake3` in the next attempt.

### 7.5 Mode 1: the bytes of a range

```text
header | hash pairs and file bytes, in tree order | end of stream
```

This is the pre-order combined encoding of the [`bao-tree`](https://crates.io/crates/bao-tree) crate with `BlockSize::from_chunk_log(4)`. There is no length prefix and no digest at the end. In full:

```text
send(offset, length):                         start with send(0, size)
  if length <= 16384:                         one chunk group
      write the file bytes [offset, offset + length)
  else:
      left = the largest 16384 * 2^k that is smaller than length
      write CV(offset, left) || CV(offset + left, length - left)      64 bytes
      if the range touches [offset, offset + left):           send(offset, left)
      if the range touches [offset + left, offset + length):  send(offset + left, length - left)
```

`CV` is the BLAKE3 chaining value of that part of the file: the standard tree hash, with chunk counters that start at `offset / 1024`, and without the root flag. The hashes inside a chunk group are not sent.

The receiver walks the same tree, starting with `blake3` from the offer:

1. At a pair, it computes the BLAKE3 parent node of the 64 bytes and compares it with the hash it expects there. The first node of a file uses the root flag. The pair gives the hashes expected below it.
2. At a chunk group, it computes the chaining value of the bytes, with the right chunk counter, and compares. A file of one group is checked as a whole BLAKE3 hash.
3. **It writes no byte that it has not checked.** At the first difference it stops the stream with code `0`. Groups that were already checked stay.
4. **After the last group of the range, the stream MUST end.** The receiver reads on until it sees the end. Even one further byte fails the range. Bao libraries leave such bytes unread and report success, so check this yourself.

A range that ends early, does not verify, or has bytes after it did not arrive. If the receiver gives the item up, the reason is `"hash_mismatch"` when a check failed, otherwise `"not_received"`.

**When the size can be trusted.** `size` is a claim. Ranges without the last group can verify even if the claim is wrong. The claim is proved when the **last** group of the file has been checked against `blake3`. Until then the receiver treats `size` as untrusted: it may cap and reserve by it, but MUST NOT report the file as whole. It SHOULD ask for the last group early.

**The file is whole** when every group from `0` to `G - 1` has been checked against the same `blake3`. Only then does it get its final name. After a restart, groups are checked again from disk before they count.

**Outboard.** The hash pairs of a whole file take `64 * (G - 1)` bytes: 64 for 16,385 bytes, about 195 MB for 50 GB, or 0.39 %. Either side can keep them, in any order on disk. It MUST read and write them in parts, not hold them all in memory, and a receiver counts them when it reserves room.

### 7.6 Stopping a stream

- **A sender that cannot go on** (its source changed, or cannot be read) ends the stream early with a normal end, **not** with a reset. A reset can overtake the header, and then the receiver cannot know which file it was for. The short stream tells it. The sender MUST NOT fill the gap with other bytes.
- **After a `cancel` or `pause`** that the sender sent or read, it resets the streams it names with code `0`. The message on the control stream names the items. The reset can overtake it, so a receiver waits for it a moment (recommended: 1 s) before it calls the item `"not_received"`.
- A receiver that does not want the rest of a stream asks the sender to stop it with code `0`. The sender then ends that stream, and the item's result comes in `complete`.
- **A receiver counts bytes and ranges, never streams.** A stream that is reset before its header tells nothing; the deadlines of §3.4 settle its item.

A sender MUST check that a source still has the offered `size` when it reads it, and stops if not.

## 8. Identity and tokens

### 8.1 Fingerprints

Two people can compare a peer's fingerprint, in person or by phone, to check that a QR code or a nearby name is who it claims to be. All apps show the same one.

```text
stream = BLAKE3("peerdrop/fingerprint/v2\0" || the 32 bytes of the EndpointId), as an output stream
repeat until there are 3 groups:
  word = the next 4 bytes of the stream, as u32 big-endian
  if word < 4294960000: group = word mod 10000, as 4 digits
  else: pass over it
fingerprint = the groups with "-" between them, such as 0220-2344-0005
```

The first 32 bytes of the output stream are the ordinary digest. Passing over large words makes every group equally likely.

| `EndpointId` | Fingerprint | |
| --- | --- | --- |
| `da8d911d06d8644c470acdd10572bf5d45a569f6bb44541a68c9ae10aae0f4d0` | `0220-2344-0005` | Zeros in front |
| `b5ab3cb14c9a3a962dfeac0bd11c9db69791e76830941130f7ef90c977679717` | `8943-8256-9719` | The third word is passed over |

A fingerprint belongs to a key and never changes. It proves nothing about a session, and is not the code of §11.2. Twelve digits are about 40 bits: enough for people who compare a key they already have, not a substitute for the full `peer_id` in software.

### 8.2 Tokens

Needs `token`. A token lets its **holder** do one thing at its **issuer**, without pairing.

| Grant | Allows | Target |
| --- | --- | --- |
| `push` | `offer` | One destination |
| `pull` | `fetch` | One share |

- **Secret:** 32 random bytes, written as `pdt_` and 43 characters of unpadded base64url. A spelling whose last character has unused bits set is invalid.
- **`token_id`:** the first 8 bytes of `BLAKE3("peerdrop/token-id/v2\0" || secret)`, as 16 lowercase hex characters.
- One token has one grant and one target, for good. The issuer reads them, and all limits, from its own record, never from a message.
- Issuer and holder store the secret as they store a private key, readable by its owner only, from the moment the file is created.

### 8.3 Proofs

The secret is never sent. Every `offer` or `fetch` that uses a token carries a fresh proof:

```json
{
  "type": "fetch",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "auth": {
    "token_id": "ccd663244d768045",
    "mac": "d323ee74078362499a913ac08638e930ae235503468612568e6518dd9608e81f"
  }
}
```

```text
mac = BLAKE3_keyed(
  key = secret,
  "peerdrop/auth/v2\0"
  || lp(challenge)         32 raw bytes, from the ISSUER's hello
  || lp(issuer peer_id)    64 hex characters, as the transport proved it
  || lp(holder peer_id)    64 hex characters, as the transport proved it
  || lp(direction)         "initiator_to_acceptor" if the holder is the initiator, else "acceptor_to_initiator"
  || lp(operation)         "offer", "fetch" or "x-pair" (§11.3), the type of this message
  || lp(stream number)     u64 big-endian, 8 bytes (§2.1)
  || lp(transfer_id)
)
lp(x) = length of x in bytes as u16 big-endian || x
```

One `challenge` serves the whole session. The stream number and the unique `transfer_id` (§4.2) make each proof good for one operation, so operations that run together do not disturb each other.

The issuer checks in this order:

1. `token` is negotiated, and `transfer_id` is new in this session. A used one is malformed (§4.2).
2. Find the record for `token_id`. None: `"token_invalid"`.
3. Compute `mac` from its own view of every field, and compare in constant time. Different: `"token_invalid"`.
4. The grant is for another operation, or the token belongs to another peer: `"token_invalid"`.
5. Past its expiry: `"token_expired"`.
6. No use or no bytes left: §8.4.

**Unknown, revoked, wrong peer and wrong operation all look the same from outside**: `"token_invalid"`, and nothing in the answer or its timing on purpose says more.

### 8.4 What an issuer can limit

| Limit | Rule |
| --- | --- |
| Policy | Ask a person each time, or accept without asking |
| Expiry | Checked when a proof arrives. An accepted transfer may finish |
| Revoking | Deletes the record. Later proofs fail. Running transfers SHOULD be cancelled |
| One peer | Bound to a `peer_id` at creation, or to the first peer whose proof passes. Two first uses at once: one wins, atomically |
| `max_uses` | A use is one **delivery**: token, holder's `peer_id` and `delivery_id` |
| `max_total_bytes` | Counts the `size` of each accepted item once per delivery. An unknown length is counted as it arrives |
| Experiments | Which experiments of §11.4 and §11.10 an offer with this token may apply. None unless named |

- **Reserve, then spend.** A use and its bytes are reserved, in one atomic step over all transfers, before a person is asked (`push`) or the `offer` goes out (`pull`). They are spent, and stored durably, just before `accept` is sent (`push`) or when it arrives (`pull`). No file byte moves before that. A decline, a cancel or a lost connection before that point gives them back.
- **Several processes on one store.** All transfers means those of every process that shares the store. Where a store does not hold what is reserved for all its processes, one process answers for it: no other may accept or serve its tokens. The same holds for which peer is the first of a token.
- A spent use is never given back. Another attempt at the same delivery needs a new proof, but no new use, and bytes that were counted are not counted again.
- All spent, or the offer needs more bytes than are not spent: `"token_used_up"`. It would fit, but not beside what is reserved: `"busy"`.
- **An unknown length** is counted in steps, each stored before its bytes are kept, so that a crash never counts too little. It needs at least one byte that is not spent to start. When no more are left, that item ends with `"too_large"`, and what arrived stays counted. In a `pull` the file sender counts, before it sends. It then ends the stream early (§7.3), and reads that item as `"not_received"`.
- **What a `pull` gives.** A share is live: each new delivery offers the files as they are then. A delivery is fixed by its first `offer` (§9.4). If the files changed when the holder comes back with that `delivery_id`, the answer is a new delivery, which needs a use and bytes of its own, or else `"token_used_up"`. The spent use stays with the first delivery, which can still go on if the files are as they were. Sharing a copy that nobody edits avoids this.

Without `max_total_bytes`, the limits of §9.2 still hold.

## 9. Receiving safely

### 9.1 Who may offer

- **On the local network**, a receiver that shows itself to everyone takes `probe` and `offer` from strangers and asks its person. Otherwise it refuses strangers.
- **A paired peer** (§11.3) may `probe` and `offer` from any network, also when strangers may not. Its offer still asks the person.
- **A peer that was unpaired** is refused everywhere, also where a stranger may ask. Only a token that fits or a new code still lets it in.
- **From anywhere else**, it MUST refuse strangers: `"unauthorized"`. A stranger has no token that fits, is not paired, and meets no session that the person opened to receive.

A path is on the **local network** if it is direct, and its remote address is loopback, link-local or private (RFC 1918, or IPv6 ULA), and it belongs to a network that this device is attached to. A relay never is. Nor is a VPN or tunnel, unless its owner says so: `100.64.0.0/10`, `fd7a:115c:a1e0::/48` and tunnel interfaces (point-to-point, PPP, or on Windows of the type "proprietary virtual") are not local. A connection can start on another path and find the local one later, so a receiver SHOULD wait up to 6 s before it refuses. If no path at all is listed by then, it knows nothing of where the peer is, and SHOULD wait on, up to 15 s in all. A path still counts only once it was seen. It SHOULD NOT wait for a peer that it refuses from nowhere, such as a paired one. A local path that was open and closed again still counts for that connection: iroh keeps only the path it prefers, and may close the local one within a millisecond. It also counts for the next connections of the same peer, for 6 s: iroh looks for the paths to a peer only every 5 s, so one that connects again at once would keep its person waiting.

A receiver bounds the work that strangers can cause, before they prove anything: handshakes at once, open prompts, and streams with an unfinished header. Peers it knows still get through.

- **Handshakes:** nobody has proved a key yet, so no peer is known. Keep a fixed number, and when there are more, end the oldest one of the address that has the most. Refusing new ones instead lets a few that never end lock everyone out. Connections of strangers make room in the same way. Count an IPv6 address by its first 64 bits.
- **Prompts:** strangers share a fixed number, and the next one gets `"busy"`. One that holds a token, or that goes on with a delivery that was accepted before, does not count.
- **Offers in pages** (§6.5): strangers get only a part of the places, and the pages that they keep share one budget of bytes, until their offer has an answer. A page that does not fit beside the others gets `"busy"` in place of its `manifest_ack`. The budget holds the largest offer of one stranger, not those of all.
- **Headers:** bound the data streams that the other peer may have open.

The Rust SDK keeps 64 handshakes, 64 connections (8 for one peer), 8 prompts, 16 data streams for each connection, and 8 offers in pages, 4 of them for strangers, whose pages keep at most 128 MiB together. In a persistent session, a peer that it knows gets 16 data streams for each transfer that may run (§4.2).

### 9.2 Writing files

1. **Reserve first.** Before `accept`, the receiver reserves what it will write: the accepted sizes, plus proofs (§7.5), plus any second copy, less the bytes of partial files that it has **verified**. The length of a sparse file is not proof of its contents. A file that starts again from `0` needs all its room again. Transfers that share a drive share one budget. Too little room: `"storage_full"`, or accept fewer items. Every end of a transfer frees its room. Free space that the system cannot report is no reason to decline.
2. **Never write past the offered `size`.** For an unknown length, take room in steps, and stop at the cap or when the room is gone. A file exactly at the cap is fine. One byte more is not. The 32-byte digest does not count.
3. **Stay inside the destination.** Check this when the file is opened, created and renamed, not only beforehand, so that a folder swapped for a link cannot lead outside. The same goes for the place of partial files. Hold the destination open and go below it one name at a time, through no link (`openat` with `O_NOFOLLOW`, `NtCreateFile` with a root handle and `FILE_OPEN_REPARSE_POINT`). A sender reads a chosen folder in the same way.
4. **Never overwrite silently.** The default is another name, or to skip. Replacing needs a person's choice. Where a folder of the item's path is taken by a file or a link, the folder gets another name too. A failure would tell the sender that something is there.
5. **Mark files from others** as downloaded (`Zone.Identifier` on Windows, `com.apple.quarantine` on macOS) **before** they get their final name (§9.2.1).
6. **Partial files** never look finished, and are bounded in number and age (recommended: 32 transfers, 7 days), also after a crash. Delete one that cannot be used again: unknown length, cancelled, or failed. A crash can leave one of unknown length: delete it once nobody can still be writing it.

#### 9.2.1 The mark of a download

| System | Mark | Written |
| --- | --- | --- |
| Windows | Stream `Zone.Identifier` with `[ZoneTransfer]`, `ZoneId=3` | Before the final name |
| macOS | Extended attribute `com.apple.quarantine`, flags `0081` | Before the final name |
| Linux, Android, iOS, browsers | None that the system reads. A browser marks its own downloads | – |

- The mark goes on the partial file. Writing it changes the modified time on Windows, so the order is: bytes, mark, time, flush, final name.
- **The disk has no place for it** (FAT and exFAT have no streams; a disk without extended attributes): the file is saved without it, and the receiver tells its own user. The sender is not told.
- **The disk has a place, and writing the mark fails:** the item is `"not_saved"`. The file never gets its final name without the mark.

### 9.3 What the receiver remembers

Before it sends `accept`, a receiver stores enough to recognise each offered item later. For each item the order is: store the intention to publish, give the file its final name, store the result, then report it. After a crash it compares the intentions with the disk. If that does not prove the save, the result is `"unknown"`.

It stores no names or paths it does not need; a digest of the fields is enough. It MAY forget old deliveries (recommended: keep 500, for 30 days), but never one while an attempt at it runs in any process that shares this store.

### 9.4 Deliveries and retries

A delivery is the file sender's `peer_id`, its `delivery_id`, and the target: the token's, or none. No other peer can ask about it or continue it.

**Without a token, the folder is not part of the delivery.** If the receiver saves somewhere else by now, the delivery goes on: what was saved counts as saved, where it is, and the rest goes to the new folder. What came by `fetch` (§6.9) is a delivery apart from what was offered without one.

**The items of a delivery are fixed** by its first offer. An item matches if its `id`, `kind`, `path`, `size` and `modified_ms` are equal, and `blake3` too where both are known. The receiver knows the digest of every file it saved.

- A retry without a manifest offers all the items, or only some of them. A retry with a manifest offers all of them, with the same `snapshot_blake3`; the page size may differ.
- An item that does not match, or a known `delivery_id` at another target: `"delivery_conflict"`. The receiver never reports a changed file as delivered.
- **A sender whose file changed uses a new `delivery_id`.** Size and time are not proof: a file can change and keep both. So a receiver MUST NOT answer for a saved file on the strength of these. A sender that knows the digest of its file as it is now SHOULD give `blake3` in the retry.

**A saved file is offered again:**

| The offer | The receiver |
| --- | --- |
| Has the `blake3` of the file that it saved | Answers with the stored result |
| Has another `blake3` | `"delivery_conflict"` |
| Has no `blake3` | Asks for proof: `accept` names the item with `offset` = `size`, and `prefix_blake3` = the digest of the file that it saved |
| Has no `blake3`, and an `offset` is not allowed for it (no `size`, or `"seekable": false`), or the receiver does not know the digest | `"delivery_conflict"`: this cannot be proved |

The sender answers a request for proof like any other (§7.2). If its file is unchanged, the stream holds no file bytes, only the digest, and the result is the stored one. If the sender starts from `0` instead, the receiver hashes the bytes and writes nothing. Another digest is `"hash_mismatch"`, and the stored result stays. A `dir`, and a file with `size` `0`, need no proof.

**How the receiver answers a retry:**

1. It checks it like any offer, with its token.
2. One attempt per delivery runs at a time, over all processes that share the receiver's store. Another waits, or is declined with `"busy"`. Where the store has no lock between processes, one process answers for it, and no other may receive with that store.
3. If nothing is left that it can take, and nothing to prove, it answers `offer` with `complete` at once, and asks nobody. Every sender MUST take `complete` as an answer to `offer`.
4. Otherwise it goes on with the rest. `accept` leaves out what it has and needs no proof of, and `complete` reports those items with their stored result. `"saved"` and `"received"` are final, and so is `"cancelled"` for an item that was cancelled by its `item_ids` (§6.7). If only proofs are missing, it asks nobody.
5. An item that is `"unknown"` after a crash (§9.3) belongs to that rest. The receiver takes it like one that never came. If its file was saved after all, there are then two, under different names (§9.2). So the sender's person decides first, as below.

**When a sender retries by itself:** after a lost connection, or as §6.4 and §6.8 say, with growing waits. It first asks about unconfirmed items (§9.5). If the answer does not settle them, a person decides, with a warning about a second copy. It does not retry what a person declined, cancelled, skipped or paused.

A receiver that fetched, and lost the connection, sends `fetch` again with the `delivery_id`. If it has everything, it answers the `offer` with `complete`.

### 9.5 `delivery_check`

Needs `delivery`. The file sender asks what became of a delivery. Asking changes nothing, needs no token and asks no person.

```json
{ "type": "delivery_check", "delivery_id": "holiday-2026" }
```

```json
{
  "type": "delivery_status",
  "delivery_id": "holiday-2026",
  "state": "ended",
  "items": [
    { "id": "1", "status": "saved" },
    { "id": "2", "status": "unknown" }
  ]
}
```

| `state` | Meaning |
| --- | --- |
| `"ended"` | No attempt runs. `items` names every item of the delivery once, with its stored result, or `"unknown"` |
| `"active"` | An attempt runs. Ask again later. No `items` |
| `"unknown"` | No record. No `items`. The fallback for an unknown state |

`"ended"` without `items`, or another state with `items`, is malformed.

`"unknown"` does not mean "never arrived". It is also the answer for a delivery that the asking peer did not send. If the delivery had a manifest, the answer comes in pages (§6.5).

### 9.6 Reusing what a peer sent before

A receiver MAY start a file with a copy of one that the **same** peer sent before, so that only what changed crosses the network. It needs no capability and no message: the receiver asks as it would for a partial file (§7.2, §7.4). The sender can still tell that it is a copy: the first attempt of a new `delivery_id` has no partial file, so if it asks with an `offset` or with ranges, it holds a copy. It is off unless the receiver's user turns it on, or an app does so for a currently paired peer as below. The name `x-content-reuse` stays reserved in case a measurement shows that a hint on the wire is needed (§11.1).

An app MAY turn on reuse only while the peer is paired with the receiver, by §11.3 or by a pairing of the app's own. In either case the user MUST have confirmed this one device, on this device or on another of their own, and the app MUST recognise it by its `peer_id` at every connection. A device that only a paired peer names is not paired. The app MUST tell its user, where it explains what pairing does, that a paired peer can tell whether its unchanged file is still there. For every other peer, including one that was unpaired and returns with a valid token, reuse MUST stay off unless the user turns it on. The rules below hold in both cases. The library and the command of PeerDrop keep it off by default.

What may be a copy is narrow, because each request shows the sender which parts the receiver holds:

- A file that this `peer_id` sent into this same folder, at the path of the new item, and that got that path as its name. The receiver notes the digest of each such file when it saves it.
- Only while the file still has the length, the modification time and the digest it noted. If the length or the time differs, the receiver does not read the file. Otherwise it hashes the whole file, as it copies it to where the new item's partial file goes, before it asks for anything. A file that its person changed since, or that another peer or program wrote, is not used: the sender would learn what is in it.
- Nothing else. The receiver opens no other file to look for one, so another peer's offer causes no work that it could time.
- One copy of a file at a time. While a partial file that holds a copy of it is kept, a new delivery gets no other copy. Without this rule, a peer that offers the same file again and again, and cancels each delivery after `accept`, would fill the disk with copies.

The notes are for this user only. Their names hash the `peer_id` and the path with a key of the folder, so that the names do not show which peer sent which path.

What the sender learns from the requests: whether the receiver still keeps an unchanged copy of the file that this sender sent there, and which parts of its new file differ from that copy. The sender knew both files already. It does not learn the size of a file that its person changed: such a file is not read, so the time before the requests does not depend on it.

The copy is checked like any partial file. With `bao_ranges` and an offered `blake3`, a part of the tree whose pair the receiver does not have counts if its bytes hash to what the pair above it says. A part that differs is asked for in ranges, or first by its last group, whose proof brings the pairs below. If a look finds more than one part that differs and none that is the same, the receiver asks for all of them in ranges: the file was rewritten, and each further look reads it again. The receiver probes a file at most a few times, and then asks for what still differs in ranges. Without `blake3`, the copy is a partial file of mode 0: the sender sends from its end if the start is the same, or from `0`. Every byte that counts was checked against the new item's root. A copy that differs everywhere costs the bytes of the whole file, one more round trip, and two more reads of the copy.

## 10. Finding a peer

### 10.1 Links

```text
peerdrop://v2/<endpoint_id>?m=<push|pull>&r=<relay>&a=<ip:port>&h=<host:port>#<token>
```

| Part | Rule |
| --- | --- |
| `v2` | Any other version is refused |
| `<endpoint_id>` | 64 lowercase hex characters |
| `m` | `push` (default): the reader offers. `pull`: the reader fetches. At most once, also if both say the same |
| `r` | Relay, an `https` URL in printable ASCII, without a user name. Between `https://` and the end or the first `/` there are only letters, digits, `.`, `-`, `:`, `[` and `]`, so `https://relay.example?x` is refused. Repeatable |
| `a` | IP address and port, such as `192.0.2.7:4000` or `[2001:db8::1]:4000`, without an IPv6 zone. Repeatable |
| `h` | Host name and port, such as `nas.example:4000`. Repeatable. It is resolved only if the route policy allows (§5.1) |
| `#<token>` | Token secret (§8.2). Its grant fits `m`. In the fragment, so that web servers and logs do not see it |

- Values are percent-encoded UTF-8, decoded once. A broken escape, or a value that is not UTF-8, makes the link invalid, also in a parameter the reader does not know. `+` is a plus sign. A writer leaves letters, digits and `-._~:/` as they are and encodes every other byte.
- Names of parameters are never encoded. A `%` in a name makes the link invalid, because some readers would take `%6D` for a second `m`.
- Ports are 1 to 65535, in digits, without a sign or a leading zero.
- A host name has at most 253 characters: labels of 1 to 63 ASCII letters, digits and inner hyphens, with dots between them. Other scripts are written in their `xn--` form. The last label starts with a letter, so that nothing that a system could read as an IP address passes for a name.
- Unknown parameters are ignored. Every `r`, `a` and `h` is a hint, and the reader uses only those that its route policy allows. A link without hints is valid.
- **Policy comes first.** A reader drops the hints that its own policy forbids **before** it resolves a name or dials, and then checks the addresses that the names gave in the same way. The DNS of the system is public lookup, so only `auto` and `direct_only` resolve an `h=` name with it. A `private_only` peer uses a DNS server from its list (§5.1), or drops the name. A name that is not found is no error while other hints are left. A reader SHOULD bound how many names it resolves and how long it waits.

#### Links in a QR code

A link in a QR code has at most 250 bytes. It keeps at most one relay and the best one or two direct hints, which are the `a` and `h` values. This order is recommended, and [`links-v2.json`](fixtures/links-v2.json) follows it:

1. The best public hint: a name, or else a public address.
2. The best private address.
3. The other public and private ones, in turns.
4. Addresses in `172.16.0.0/12` and `100.64.0.0/10`, which often belong to a container or a VPN.
5. Loopback and link-local addresses.

Take the first direct hint that fits, then the first relay that fits, then one more direct hint that fits. **If the peer has direct hints or relays and not one of each kind fits, there is no QR code.** Then give the full link as text or as a file. The full link always keeps every hint.

#### Who can read a link

**The whole link is a secret if it has a token.** Whoever reads it can use the grant.

- **The `peerdrop` scheme proves nothing about the app that opens it.** Any app on a device can register the scheme, and the system may hand the link to that app without a word (RFC 8252 §8.1). The proof of §8.3 does not help here, because that app holds the secret.
- **For access that matters**, use a link that the system ties to one app (Android App Links, iOS Universal Links), or save the link to a file, such as `inbox.secret`, and import it in the app. Short expiry and a single use limit the damage in every case.
- Do not put a link with a token on a command line, in a log or in a diagnostic report.

#### Links behind a web page

```text
https://example.app/receive#<encoded>
```

`<encoded>` is the whole `peerdrop://v2/...` link, percent-encoded once, with only letters, digits and `-._~` left as they are. A browser does not send the fragment to the server. The page that opens it:

- MUST load no script, style, image or font of others, and no analytics. Its Content Security Policy starts from `default-src 'none'`.
- MUST read the fragment and remove it from its address in its first script, before the rest of the page. It does the same when the fragment changes later.
- MUST check that the result is a `peerdrop://v2/` link before it makes a button or an address of it, and MUST NOT store it or send it anywhere.
- SHOULD open the app only when the person asks for it, as the scheme is as open here as anywhere else.

[`receive.html`](../../interop/web/receive.html) is such a page in one file. Send `Content-Security-Policy: frame-ancestors 'none'` with it, which a page cannot say for itself, and make sure that your host adds no script.

**What this does not protect:** whoever controls the site can change the page and read every later link. Extensions, the browser's own history and its synchronisation may have seen the address before the page removed the fragment. The app in which the link was sent has it too.

### 10.2 The local network

Optional. A peer that shows itself advertises with DNS-SD over mDNS:

- **Service:** `_peerdrop._udp.local.`
- **Name:** the `EndpointId` in lowercase base32 without padding (RFC 4648), 52 characters. The records give addresses and port.
- **TXT:** `user-data=v=2 rev=<r>`: the major version, and up to 8 characters that change when the labels or capabilities change. `relay=<url>` is optional and follows the route policy. `slot=<n>` belongs to the experiment of §11.2. Readers ignore parts they do not know.
- **No names in the clear:** no label of a person or device is in these records.

A peer that speaks version 1 too has the same one record, with the newest version that it speaks. So a reader that meets a higher version than it knows SHOULD still show that peer, and dial it with the versions that it speaks itself. The ALPN decides whether both have one in common (§2.2). A link-local IPv6 address comes without a zone, so a reader tries it on each of its local networks.

One peer is one `EndpointId`, however many addresses and interfaces announce it. Dial its local addresses first: those on a network that this device is attached to (§9.1).

**Without mDNS** (a network that blocks multicast, a system that does not permit it, or a hotspot that a phone opens), a link with an `a=` or `h=` hint is enough, as text or as a QR code. It needs no internet.

**`probe`** asks such a peer for its labels. It is alone on its connection: the initiator opens control stream 0, sends `probe` without any `hello`, reads one answer and closes with code `0`. A `probe` after a `hello`, or the reverse, is malformed.

```json
{ "type": "probe" }
```

```json
{
  "type": "profile",
  "protocol": 2,
  "app": "Waft",
  "app_version": "2.0.0",
  "device_name": "Alex's laptop",
  "device_kind": "desktop",
  "capabilities": ["fetch", "token", "delivery"]
}
```

The labels follow §4.1. Who gets this answer depends on how far the peer shows itself:

| Shows itself to | mDNS | A stranger's `probe` on the local network | A paired peer's `probe` (§11.3), from anywhere |
| --- | --- | --- | --- |
| everyone | advertises | `profile` | `profile` |
| contacts only | need not advertise | `refused` | `profile` |
| nobody (off) | does not advertise | `refused` | `profile` |

So a paired peer finds a hidden one without any advertisement: it dials the full `peer_id` at the addresses it kept, or with a lookup that its route policy allows. A peer that does not show itself to this one answers:

```json
{ "type": "refused", "reason": "not_discoverable" }
```

`reason` is `"not_discoverable"` (the fallback) or `"busy"`.

## 11. Extensions outside v2.0

Nothing here is part of v2.0. A peer leaves all of it off unless its user or an app as described below turns it on, and never claims it in a conformance report.

**An app may turn an experiment on for everybody who uses it.** Its maintainer then stands in for the person wherever this document says that a person turns an experiment on. All of this MUST hold:

- The maintainer decided it openly, where anybody can read the decision.
- The app says, where the experiment is used, that it is an experiment and that nobody outside the project has reviewed it.
- Turning on an experiment gives no permission by itself. Every pairing, grant and other permission still needs the yes of the person it concerns. Holding files for others, taking unknown senders (§11.11) and running a relay for others (§11.8, §11.12) are such permissions. The same rules for asking about an offer apply whoever turned the experiment on. For example, only a grant that the person gave and that covers the whole offer can replace the question under §11.13.

An app that makes this choice takes the risk of using an experiment before review. The requirements for turning it on by default in PeerDrop, including the reviews named below, still apply. The library and the command of PeerDrop keep every experiment off by default.

### 11.1 Reserved experiments

The [offline list](fixtures/experiments-v2.json) reserves the names this section uses
for experiments, message types and fields, including drafts and names later retired.
Reservation prevents reuse by an app (§11.7). It confers no support or permission.
In particular, `x-relay-list`, `x-rendezvous` and the names of their documents never go into a
session greeting (§11.8, §11.12). See [how to choose an app name](../extensions.md#choose-an-app-name).

`x-exec-mode` and `x-symlink` are specified in §11.4, `x-preview` in §11.5, `x-compress-zstd` in §11.6, `x-relay-list` in §11.8, `x-small-batch` in §11.9, `x-text-intent` in §11.10, the permissions and results of `x-peerdrop-hold` in §11.11 and `x-rendezvous` in §11.12. Draft extension RFCs outside this document reserve `x-webrtc` ([`extensions/x-webrtc.md`](extensions/x-webrtc.md)), `x-striped` ([`extensions/x-striped.md`](extensions/x-striped.md)) and `x-content-reuse` ([`extensions/x-content-reuse.md`](extensions/x-content-reuse.md)); `x-content-reuse` needs no wire format for what §9.6 allows today. An experiment becomes part of a later version when it has measurements, two independent implementations and bad-input vectors.

### 11.2 Meeting by code: `x-short-code` and `x-pake-pair`

Two people say a short code to each other, and their devices prove to each other that both know it. `x-short-code` then lets the device that typed the code (the initiator) send to the one that showed it, once. The code invites no `offer` the other way. Only the first `offer` of the initiator in the session counts as invited by the code, in a session of either kind (§4.2) and also if it is declined. The acceptor treats each later one as a stranger's. The code invites no `fetch` either: the acceptor judges one as if no code had been used, so a revoked peer stays out and a stranger stays a stranger. `x-pake-pair` is for pairing (§11.3). Both share the exchange below.

**Nobody outside this project has reviewed this cryptography.** It stays off by default in PeerDrop. Before PeerDrop turns it on by default, several AI models from different companies review it, each on its own ([#169](https://github.com/Today20092/peerdrop/issues/169)). An implementation MUST keep it behind a switch that a person, or an app for its people (§11), turns on, and MUST NOT call it reviewed, proven or safe.

**The code** is a slot, then three secret words:

```text
417-abandon-zebra-useful
```

- **Slot:** 1 to 999, without zeros in front. It says which code of which device is meant. Everyone may see it.
- **Words:** each one picked at random, with equal chances, from the 2,048 words of [`code-words-v2.txt`](fixtures/code-words-v2.txt) (the English list of BIP 39). That is 33 bits. They are never sent.
- **Reading what a person typed:** take ASCII only. Make capitals small. Cut at every run of spaces, tabs, line ends, form feeds and `-`, and drop empty parts. There must be four parts: a slot, and three words of the list. Join them with `-`. Anything else is no code: say so, and do not connect.

**The number `w`** that a code stands for, where `extension` is `x-short-code` or `x-pake-pair`, and `p` is the order of the edwards25519 base point:

```text
w = scrypt(password = the joined code, salt = "peerdrop/pake/v2\0" || extension,
           N = 32768, r = 8, p = 1, length = 64), read as a little-endian number, mod p
```

**The exchange** is SPAKE2 as in RFC 9382, suite edwards25519, SHA-256, HKDF, HMAC. A is the initiator and uses M. B is the acceptor and uses N.

- M = `d048032c6ea0b6d697ddc2e86bda85a33adac920f1bf18e1b0c6d166a5cecdaf`
- N = `d3bfb518f44f3430f29d0c92af503865a1ed3281dc69b35dd868ba85f886c4ab`
- **Shares:** `pA = x*G + w*M` and `pB = y*G + w*N`, with new random `x` and `y` below `p` for every exchange.
- **Good points:** refuse a share that is not the one right encoding of a point, has a small order, or is not in the subgroup of the base point. Refuse the identity as `K`, with the cofactor 8 in it.
- **Transcript** `TT` as in RFC 9382 §3.3, with the two `peer_id`s as identities: 64 hex characters each, as the transport proved them. Lengths are 8 bytes little-endian. `w` is 32 bytes **big-endian**.
- **Key schedule** as in RFC 9382 §4: `Ke || Ka = Hash(TT)`, then `KcA || KcB = KDF(Ka, nil, "ConfirmationKeys" || AAD)`, 16 bytes each. The AAD is `peerdrop/pake/v2`.
- **Confirmation:** `cA = HMAC(KcA, TT)` and `cB = HMAC(KcB, TT)`, 32 bytes each, compared in constant time.
- `protocol = 2` is bound by the salt, which makes `w` and so every key, and by the AAD.

**The messages** run on control stream 0, right after both `hello`s listed the extension, as the first thing there and once for each connection:

| Step | Who | Message | Fields |
| --- | --- | --- | --- |
| 1 | Initiator | `x-pake-share` | `slot`, and `share`: `pA` as 64 hex characters |
| 2 | Acceptor | `x-pake-share` | `share`: `pB`, without `slot` |
| 3 | Initiator | `x-pake-confirm` | `mac`: `cA` as 64 hex characters |
| 4 | Acceptor | `x-pake-confirm` | `mac`: `cB` |

With `x-pake-pair` it goes on as in §11.3. With `x-short-code` the session goes on as in §4.2: the initiator sends its `offer`. The acceptor knows now that this peer was invited. That it still asks its person is its own matter.

- In place of step 2 or 4 the acceptor sends `decline` with `"unauthorized"` and without `transfer_id`, then ends the connection. The reason is the same for a wrong, old, used, exhausted or unknown code.
- A bad share, or a message out of turn, is malformed. So is a `cB` that does not fit.
- Each wait ends as that for `hello` does (§3.4).
- Frames are at most effective `max_control_bytes` long.

**Guesses.** Each exchange lets the other side test one code. So both sides count, and store the count durably **before** they go on:

1. The acceptor first checks that the `share` of step 1 is a good point, before it looks at the `slot`. A bad one uses no guess, and is malformed for every slot alike. For a good one it counts a guess before it computes or answers anything else, in one atomic step over all its connections and over all processes that share its store. Where a store cannot lock out other processes, one process answers for it: no other may open, try or use its codes. **A code has three guesses, for all peers together**, and an exchange that breaks off has used one. A fourth is declined.
2. The acceptor marks the code as used in one such atomic step after `cA` passed and before it sends `cB`. Of two peers that knew the code, one gets in. A code works once, also if the transfer after it fails.
3. The initiator sends at most three shares for one code and purpose (`x-short-code` or `x-pake-pair`), to whomever, and none for that purpose after it worked once. It counts by `w`, which differs between the two, over the same processes as in rule 1. It keeps only a hash of `w` for this, never `w`. It MAY forget the count 24 hours after the first of these shares, or after the code worked: no code works that long.
4. A code has an end: 10 minutes is recommended, an hour is the most. It is checked at step 1 and again at rule 2, with the clock of the device that showed the code, because the time has to survive a restart. A clock that is set back makes the code work for longer. Its three guesses and its one use still hold.
5. All this holds after a restart. An acceptor that cannot store a count declines. It keeps `w`, not the code, as it keeps a private key, and deletes it once no further exchange may start. When only the time ran out, that is as soon as it meets the record again: at a guess, or when it makes another code.
6. A slot stays taken until the end of its code, also when that is used or exhausted. A peer picks a free slot at random, and not one that another peer shows. With none free, it makes no code.

Anyone who can reach the acceptor can use up the three guesses. That stops the meeting and lets nobody in. The people make a new code.

**Finding the other device** needs no server. While the code works, the acceptor adds ` slot=<n>` to its `user-data` (§10.2). The initiator looks for that slot on the local network. If two peers show it, one of them may be after the code: it connects to neither, and its person asks for a new code. With a link, the code works over any route that the policies allow.

With the [draft TCP binding](extensions/lan-bindings.md#5-where-a-peer-listens) on, the acceptor can also announce its TCP port in the same record. The slot and the proof of the code stay the same.

**Names.** Until step 4 is over, no side sends a label on this connection, also not in `hello` (§4.1). A code changes nothing about who gets a `profile`: a `probe` comes on a connection of its own, and §10.2 decides the answer. A peer MAY hide from strangers while it shows a code.

**The number that people compare** belongs to one session, unlike a fingerprint (§8.1). It comes from `Ke`, after both MACs passed. Never from `K`, `Ka`, `KcA` or `KcB`: RFC 9382 keeps these for the confirmation.

```text
stream = BLAKE3("peerdrop/sas/v2\0" || lp(Ke) || lp(smaller peer_id) || lp(larger peer_id)), as an output stream
word   = the next 4 bytes as u32 big-endian, passing over words of 4294000000 and above
number = word mod 1000000, as 6 digits, written 000-000
```

`lp` is as in §8.3, and `peer_id`s are compared as text. Both devices show the number. With `x-short-code` the people may compare it, and for pairing they have to (§11.3).

**Vectors.** [`spake2-v2.json`](fixtures/spake2-v2.json) holds published ones for the two halves: the key schedule of RFC 9382 on P-256, and the points of RFC 9588 on edwards25519. Nobody has published any for both together. Those in the file are **self-generated**, by a program that shares no code with the two peers that check them.

### 11.3 Pairing: `x-pake-pair`

Two people let their devices know each other from now on. Each device pins the full `peer_id` of the other. The switch, and what may be said about it, are those of §11.2.

**What it gives.** A paired peer may `probe` and `offer` from any network (§9.1, §10.2), and its offers still ask the person. **It gives access to no folder and no share.** Those have grants of their own, which no pairing makes and no unpairing takes back. A peer MUST keep the two apart.

One more experiment, off by default, differs in two points: with a **receive grant** (§11.13), the receiver's person lets one paired peer leave files in one folder without a question, and unpairing ends that grant. Pairing makes none.

A pairing is alone on its connection: after both `hello`s listed `x-pake-pair`, one of the two ways below, and no `offer`. There is one new message, `x-pair`. It means "my person said yes". Its fields are the four labels of §4.1 (`app`, `app_version`, `device_name`, `device_kind`), each optional and with the same lengths, and an optional `auth` (below).

The [draft TCP binding](extensions/lan-bindings.md#5-where-a-peer-listens) adds an optional `x-lan-tcp` field to `x-pair` for the addresses where that device listens. It grants no access and never goes in a greeting.

**By code.** The acceptor shows a code for `x-pake-pair`, and both run the exchange of §11.2. Then both devices show the number, and people compare it:

1. The initiator's person says yes. The initiator sends `x-pair`.
2. The acceptor asks its person once, with the number, the name in `x-pair` and the fingerprint (§8.1). On a yes it stores the peer **durably**, then answers with `x-pair`.
3. The initiator stores the peer durably and closes with code `0`.

**By QR code.** The acceptor shows its own link (§10.1) as a QR code, and the initiator's person scans it from that screen. The link holds the full `peer_id`, and the transport proves it, so the initiator knows who answers. The exchange of §11.2 is left out, and `x-pair` comes right after the `hello`s. Steps 1 to 3 are the same, but there is no number: in step 2 the acceptor's person MUST compare the initiator's fingerprint with the one that the other device shows as its own.

- A link that came in a message proves nobody. Pair by code then.
- A fingerprint is 40 bits. Somebody can search for a key with the same one in advance. So the acceptor MUST take pairings by QR code only while its person has that screen open, and for a few minutes at most. The library does not close this window by itself: the app MUST close it when the screen goes away. No access decision uses a fingerprint alone. The acceptor SHOULD let its person scan the other device's link in turn where it has a camera: an app that did so compares the full `peer_id`.
- An acceptor that only opened pairing by code answers a bare `x-pair` with `decline` and `"unauthorized"`. Nobody gets around the code.
- An acceptor MAY take pairings by QR code only from some peers, such as those it saw nearby. It leaves `x-pake-pair` out of its `hello` to the others.

**A link with a secret.** The acceptor MAY put a secret of its own in the link that it shows (§10.1), such as one that works once. The initiator's `x-pair` then proves it, as an `offer` proves a token (§8.3): `auth` holds `token_id` and `mac`, with `operation` `"x-pair"`, stream number `0` and an empty `transfer_id`. The secret is never sent. The proof needs the `challenge` of the acceptor's `hello`. If that has none, an initiator whose link holds a secret MUST stop before it sends `x-pair`, and never leaves the proof out. An acceptor that sent no `challenge` accepts no proof. A proof of the wrong form proves nothing, and is not malformed. The acceptor checks the `mac` against the secrets it gave out; a secret is no grant (§8.4), and opens no folder. An acceptor without a person, such as an always-on device, SHOULD take a pairing by QR code only with such a proof, and SHOULD let the secret work once. Then it checks the proof and uses the secret up in one atomic step, over all its connections and all processes that share its store, before it stores the peer. So of two connections at once with the same secret, one pairs. By code, `x-pair` carries no `auth`.

**A no.** In place of `x-pair`, either side sends `decline` without `transfer_id`. `"user_declined"` is a person's no, also for numbers that differ. The side that hears it closes with code `0`, and nothing is stored. While the acceptor's person thinks, their device keeps listening: a `decline` or a lost connection ends the question. The initiator MAY read only after its own person's yes, as nobody is asked on the other side before that. If the connection is lost by then, it stores nothing. Waiting for a person takes as long as for an answer to an offer (§3.4). After it, the acceptor sends `decline` with `"no_answer"`, and an initiator closes with code `0`. Any other message is malformed.

**Half a pairing.** If the last `x-pair` is lost, only the acceptor has stored the peer. That is harmless: each side answers only for what it trusts itself, and the other one can do no more than ask. Pairing again completes it. Two people who start at the same time, each from their own device, run two pairings on two connections. Both end with the same two records.

**What a device stores** for each peer: the full `peer_id`, a label, the state `paired` or `revoked`, when each began, and where the peer was. The label is the person's choice, or else the name in `x-pair`, cleaned as in §4.1. No two paired peers have the same label, compared in small letters and in no other way: names that only look alike, or write the same letters in another Unicode form, count as different and get no warning. No access depends on a label. Of two pairings that want one label at the same time, one gets it: check and store in one atomic step.

**A key that changed.** Trust belongs to the `peer_id` and never moves to another one. When a peer with another `peer_id` has the name of a paired one, its device was set up anew, or somebody pretends to be it. Then:

- It is a stranger. It may not `probe` or `offer` more than any other.
- Where it may ask, the question MUST warn that this name belongs to another key.
- In a pairing, the device MUST NOT store it under that label on a plain yes. The person either gives it another label, or says that they checked the new key. Only the latter replaces the old key, which is `revoked` first, and only the one that the person was shown: if the label is another paired peer's by the time it is stored, nothing is. Without either, the acceptor answers `decline` with `"unauthorized"`, and the initiator stores nothing.

**Unpairing** works at once and on one side alone, without the other device. From then on that side:

- cancels running transfers with the peer, in both directions (§6.7), and answers an open question of it with `"unauthorized"`;
- answers its `probe` with `refused`, and its `offer` without a token or a new code with `"unauthorized"`;
- keeps the record as `revoked`, so that the peer also stays out where strangers may ask, and after a restart.

**With a token as well.** Each of the two lets the peer in by itself, and ends by itself:

- Unpairing also cancels what runs with a token. The token still admits the next offer that proves it, so an app SHOULD tell its person about the tokens that this peer can still use.
- Revoking the token ends only what used it (§8.4), and the peer stays paired. An offer with a proof stands or falls with its token: one that fails is `"token_invalid"`, and never an offer of the paired peer.

The other device is not told. It finds out when it is refused.

**A lost device.** Its owner unpairs it on every device that trusts it. The new device has a new key, so it pairs like any other. It gets the old label without a warning, as no paired peer has it any more. A device whose key is copied cannot be told from the original: unpair it.

**Vectors.** [`pairing-v2.json`](fixtures/pairing-v2.json) holds the message and scenarios with two or three devices: both ways to pair, a no, a changed key, pairings at the same time, and unpairing. [The guide](conformance.md#play-the-pairing-scenarios) explains the steps.

### 11.4 Metadata: `x-exec-mode` and `x-symlink`

Two experiments that carry more than the bytes of a file. Each is separate, and each is off by default. A peer lists one only when its person turned it on, and only if it can do what it promises: a receiver that cannot keep execute bits, or cannot make a link through the destination it holds open (§9.2), does not list it.

**`x-exec-mode`** adds one field to a `file` item: `"x-exec": true` means the file may be run on the sender's system. `false` means the same as leaving it out. On any other kind the field is malformed, also with `false`.

**`x-symlink`** adds an item kind, a link. An offer with both:

```json
{
  "type": "offer",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "items": [
    { "id": "1", "kind": "file", "path": "tools/run.sh", "size": 120, "x-exec": true },
    { "id": "2", "kind": "x-symlink", "path": "tools/latest", "x-target": "run.sh" }
  ]
}
```

`x-target` is the text of the link, relative to the folder of `path`, with `/` between its parts. One longer than 4,096 characters (Unicode scalar values, as `maxLength` counts them) is malformed; one longer than effective `max_path_bytes` in UTF-8 bytes is refused (rule 1 below). An `x-symlink` item must have a nonempty `x-target`. No other kind may have `x-target`. Breaking either rule makes the whole offer malformed. As everywhere, `null` in either field means the field is left out. Fields of files mean nothing on a link. Within an offer a link is like a file: a path that is also a folder of another item is the sender's mistake (§6.3). Neither field is part of `snapshot_blake3` (§6.5), or of what makes an item match (§9.4).

**Without the capability.** A peer that implements this experiment reads these fields and this kind as malformed when the capability is not negotiated (§4.3), also `"x-exec": false`. A peer that does not implement it knows neither string, and the core rules decide: it ignores `x-exec` and `x-target` as unknown fields (§3.2 rule 3), and leaves an `x-symlink` item out as a kind it does not know (§6.1). It then saves the file without the bit and makes no link. A sender sends neither to a peer that did not list the capability (§4.4). What it does instead is different for the two, and is below.

**When a receiver applies them.** Only when all three hold:

1. The capability is negotiated, so its person turned it on. A peer that listed it only to send, and then takes offers on the same connection (§4.2), applies only what it would list as a receiver.
2. The person said yes to this offer, or the offer is one that needs no question, such as one that proved a token with `auto_accept`. A paired peer's offer needs one (§11.3), and a receive grant (§11.13) never covers a link, or an execute bit that the receiver would apply. An app that asks shows that the offer holds links or programs.
3. If the offer proved a token, the token permits this experiment. A token permits none unless its issuer named it at creation.

Otherwise a link is left out of `accept` and its result is `"skipped"`, and a file with `x-exec` is saved without the bit.

**An execute bit** is set before the file gets its final name, and only where the receiver may read it: owner, group and others each get execute if they have read. Nothing else of the mode travels, and the file never gets set-user-ID or set-group-ID.

**A link target** is refused, and the item is `"skipped"`, if it:

1. is longer than effective `max_path_bytes`, or holds a control character (`0x00` to `0x1F`, `0x7F`) or `\`
2. is absolute: starts with `/`, or with a drive such as `C:`
3. ends with `/`, or has an empty or `.` part
4. has a `..` part after a name. `..` may only come first, as in `../../a`
5. has as many `..` parts as folders above the link's `path`, or more, so that it leads out of the item's top folder. A link at the top of the destination, with no folder above it, is refused whatever its target. Every target lands inside the top folder of its own item: `x/l` → `..` would name the whole destination, which held the receiver's files before, and a program that later follows links while it packs `x` would take them all
6. has any name, folded as item paths are (§6.3), equal to the name of the receiver's place of partial files, wherever that name stands

Rule 4 stops **chains**: a link in the middle of a target may point anywhere inside the destination, so a `..` after it would climb from there, not from where the text says. With `..` only at the start, the climb goes through the real folders above the link, which a receiver made through no link (§9.2). Every link a receiver makes then stays inside the top folder of its item, and so do targets that pass through other links of the offer.

**Known limit.** The receiver checks a target as text. A link or junction that its person already had inside the destination is not seen: a target that passes through one leads wherever that one leads. The receiver never writes or reads through a link it makes, so this matters only to programs that later open the link. Send links only into a destination that holds no links of its own.

The receiver makes the link in the folder of its `path`, which it holds as in §9.2, and never writes or reads through it. It never replaces anything: where the name is taken, the link gets another name as a file would. A link that the system refuses to make is `"not_saved"`. A target that does not exist is fine.

**The sender** offers a link as `x-symlink` only when its person chose that, and only one whose target passes the rules above as it would arrive, so it never names what is outside the folder its person chose. Other links are reported to its person and not offered, as without the experiment. It never follows a link inside a chosen folder, so a link that loops cannot hold it. A file with any execute bit gets `"x-exec": true`, where `x-exec-mode` is on. If the other peer does not list the capability:

- **`x-exec-mode`:** the sender leaves `x-exec` out, sends the file, and tells its person how many files went without the bit. The bit is no requirement of §4.4: the bytes are the same, and the person there can still allow the file to run.
- **`x-symlink`:** the sender stops before `offer` (§4.4), because without its links a folder is another folder.

Both are also true of a peer that answers a `fetch`. It declines with `"unsupported"` where a sender would stop.

**Special files.** With or without these experiments, a sender never offers a FIFO, a socket or a device. It reports each to its person and leaves it out.

**Schema and vectors.** [`x-metadata.schema.json`](schema/x-metadata.schema.json) holds the two fields; an item passes it beside the schema of v2.0. [`metadata-v2.json`](fixtures/metadata-v2.json) holds targets to take and to refuse, items that are malformed, offers of a file beside a link, and how the execute bit follows from a mode. `control-v2.json` holds offers with these fields that are malformed without the capability.

### 11.5 Previews: `x-preview`

A peer that fetches a share (§6.9) may ask for small pictures of some of its items before it chooses what to take. Off by default: a peer lists `x-preview` only when its person turned it on, the one that fetches to ask and the one that shares to answer.

**When.** Only in a `fetch`: once the `offer` that answers it is whole, which for a paged offer is after the last `manifest_ack` (§6.5), and before the receiver's `accept`, `decline` or `complete`. Only items of that offer may be previewed, so a preview shows nothing that the share, and its token, does not let this receiver take already. A preview spends no use and counts no bytes of a token (§8.4). Outside that window either message is malformed, as both are without the capability.

```json
{ "type": "x-preview_request", "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc", "items": ["000001", "000007"] }
```

`items` names 1 to 8 ids, none twice. Anything else is malformed: a request for more is one too many at once. The receiver sends its next request only after the last answer to this one, and it starts the 60 s data clock of §3.4 for each answer.

The sender answers every id with one `x-preview_data`, in the order of the request:

```json
{ "type": "x-preview_data", "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc", "item_id": "000001", "format": "png", "width": 64, "height": 48, "data": "iVBORw0KGgo=" }
```

```json
{ "type": "x-preview_data", "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc", "item_id": "000007", "reason": "too_large" }
```

It has either `data` with `format`, `width` and `height`, or `reason` and none of these. `data` is the standard base64 of the picture, with padding, and with 0 in the bits that padding leaves over: one that decodes to the same bytes in another way is malformed. Its frame may be as long as effective `max_list_bytes` (§3.1). `format` is `"jpeg"`, `"png"` or `"webp"`. `reason` is one of:

| Reason | When |
| --- | --- |
| `"unauthorized"` | The id is not an item of this offer, or not a `file`. A link is never previewed, even where it has bytes to read |
| `"unsupported"` | Its first bytes are none of the three formats below: SVG, HTML, GIF and all else. Also a header that cannot be read, and an item that the sender does not read: one without a `size`, or one it can read only once, such as a stream |
| `"too_large"` | Over a cap of the table below |
| `"busy"` | No room now: the sender prepares 2 previews at once over all its sessions, and reads at most 64 files for previews in one session, whatever they show |
| `"internal"` | Anything else, such as a file that cannot be read, one whose size or modified time is no longer that of the offer, or a read that takes more than 10 s. The fallback for an unknown code |

**The preview is the file itself.** A sender never decodes a picture, and never makes a smaller one. It reads the file again, apart from its transfer, at most the byte cap and one byte more, checks the header, and sends the bytes as they are, or refuses. A file larger than the cap has no preview; a sender MAY say `"too_large"` from its offered `size` alone.

| Cap | Value |
| --- | --- |
| Bytes of the file | 40,960 |
| Width and height | Each at most 8,192 pixels |
| Pixels, width × height | 4,194,304. A decoder needs 16 MiB for them at 4 bytes a pixel, and 32 MiB for a PNG of 16-bit RGBA, at 8 |
| Frames | 1: an animated picture is `"too_large"` |

**The header** decides, before any byte is decoded, in this order: (1) the format, by its first bytes; (2) the header can be read within the bytes there are; (3) a second frame; (4) width, height and pixels; (5) the number of bytes. The first that fails gives the answer. Integers are unsigned. A width or height of 0 makes the header unreadable.

- **PNG** starts with `89 50 4E 47 0D 0A 1A 0A`. The next chunk is `IHDR`, of length 13: width and height are its first two big-endian u32. Then chunks follow, each a big-endian u32 length, a 4-byte type, the data and a 4-byte CRC, until `IDAT` or `IEND`. An `acTL` chunk before that is animation. A chunk that does not fit in the bytes, or no `IDAT`, makes the header unreadable. CRCs are not checked.
- **JPEG** starts with `FF D8 FF`. From byte 2 on, a marker is `FF` and a code; more `FF` bytes before the code are fill. Codes `01` and `D0` to `D7` stand alone. Every other code is followed by a big-endian u16 length of at least 2, which counts itself. The first marker with a code of `C0` to `CF`, except `C4`, `C8` and `CC`, gives the height in the two bytes after the length and one byte of precision, then the width. Its length is at least 8, so that these and the number of components lie inside it. A height of 0, a shorter one, a segment that does not fit, or `DA` or the end before such a marker makes the header unreadable. JPEG has no second frame.
- **WebP** starts with `RIFF`, 4 bytes, `WEBP`. Chunks follow, each a 4-byte type, a little-endian u32 length and the data, padded to an even length. The first chunk is one of:
  - `VP8 `: its bytes 3 to 5 are `9D 01 2A`; width and height are the low 14 bits of the little-endian u16 at bytes 6 and 8.
  - `VP8L`: its byte 0 is `2F`; in the little-endian u32 at byte 1, width is 1 + bits 0 to 13 and height 1 + bits 14 to 27.
  - `VP8X`: bit `02` of its byte 0, or an `ANIM` or `ANMF` chunk anywhere in the bytes, is animation. Width is 1 + the little-endian u24 at byte 4, height 1 + that at byte 7. A decoder may go by the picture inside and not by this canvas, so a `VP8X` that is not animation needs a `VP8 ` or `VP8L` chunk after it: the first of them, read as above, has the same width and height. A different size, or none, makes the header unreadable.

  A first chunk of another type, or one that does not fit, makes the header unreadable.

**The receiver** checks `data` the same way before anything else sees it: it must pass, and its format, width and height must be those of the message. A preview that fails is dropped, and the item is shown without one. An `item_id` other than the next one of its request is malformed. A receiver hands a preview only to a decoder of that one format, never to one that guesses, and never shows it as a page or a document.

**Schema and vectors.** [`x-preview.schema.json`](schema/x-preview.schema.json) holds the two messages. [`preview-v2.json`](fixtures/preview-v2.json) holds pictures to take and to refuse, among them headers of a few bytes that declare huge pictures, animations, SVG and HTML, and messages that are malformed.

### 11.6 Compression: `x-compress-zstd`

The file sender packs a file's bytes with [Zstandard](https://www.rfc-editor.org/rfc/rfc8878), one file at a time. Text and logs take fewer bytes on the wire; files that are packed already do not change. A peer lists `x-compress-zstd` only when its person turned it on, and both lists MUST hold it before a packed stream is sent.

**The stream.** A packed stream is a mode 0 stream (§7.2) with `flags` `1`:

```text
header | one Zstandard frame | BLAKE3 of the whole file, 32 bytes | end of stream
```

- `offset` and `body_len` count **file bytes**, as in §7.2: the frame unpacks to exactly `body_len` bytes. `body_len` MUST be known, so a file without `size` is never packed.
- The digest is of the file's own bytes, as in §7.2, never of the packed ones. A receiver checks it as §7.3 says.
- One stream holds one frame, and a frame holds the bytes of one file. Nothing is packed across files, and ranges (mode 1) are never packed.
- The frame needs no dictionary, and its window is at most 8 MiB (`window_log` 23 or less). A checksum in the frame is allowed and adds nothing.
- The body starts with the 4 bytes of a Zstandard frame, `28 B5 2F FD`. A receiver checks them before it gives a byte to its decoder. Skippable frames and the formats of zstd before 1.0 are never sent: some libraries still read the old formats, and those skip the window limit.
- `flags` `1` in mode 1, with an unknown `body_len`, or between peers that did not both list `x-compress-zstd`, and any other value of `flags`, are a bad header (§7.1).

**Unpacking with bounded memory.** A receiver unpacks as the bytes arrive, never more than a fixed amount at a time, and counts what it unpacked before it writes it. It never holds a whole file or a whole frame. It MUST refuse a window over 8 MiB before it reserves one. Its memory is then the window, its buffers and nothing that depends on the file. The item is `"not_received"`, and the receiver stops the stream with code `0` at once, when:

- the frame unpacks to one byte more than `body_len`: a small frame can claim to make far more, and the receiver stops at that byte, not at the end;
- the body does not start with `28 B5 2F FD`;
- the frame asks for a dictionary or a larger window, or is not valid Zstandard;
- the frame ends with fewer than `body_len` bytes, or the stream ends inside it;
- anything but the 32 bytes of the digest follows the frame, also a second frame.

A receiver keeps no part of a packed stream that did not end whole, however it ended: a few bytes of RLE can make most of a large file, so a stream cut short would fill the disk for nothing. It deletes what that stream wrote, and the next attempt of the file starts from `0`. A part kept from a plain stream may still be finished by a packed rest, with `offset` as in §7.2.

**What to pack.** The sender decides per file. It SHOULD send files that do not shrink as plain mode 0 streams: files whose name says they are packed already (such as `.zip`, `.jpg`, `.mp4`, `.zst`), and files whose first bytes do not shrink by an eighth. The Rust peer packs the first 256 KiB at level 1 to see. A peer MAY never pack and still list `x-compress-zstd`, to unpack what it receives.

**What the size tells.** As with any compression, how small a file packs says something of its content. Each frame holds one file only, and no token, code or control message is ever packed. The risk that is left is a secret and text that an attacker wrote in the same file, where the packed size can tell whether a guess matches the secret.

**Vectors.** [`compress-v2.json`](fixtures/compress-v2.json) holds packed streams and their results, built by hand with raw and RLE blocks: a zip bomb of 256 MiB in 8 KiB, the window at and over 8 MiB, a dictionary, a second frame, a frame that is cut, a frame of zstd 0.7, skippable frames, and bad headers.

### 11.7 An app's own experiments

An app that carries its own messages beside files, such as whether a contact is online, uses a persistent session (§4.2) for them instead of a second connection. It names each experiment itself: an `x-` capability (§4.4) that §11 does not take, made of at most 64 lowercase letters, digits, `-` and `_`. It lists it in its `hello` only where it speaks it, and only with `multi_transfer`.

- **The message.** Its `type` is the name of the experiment, and its other fields belong to the app. The rules of §3.1 and §3.2 hold for it, and effective `max_control_bytes` is its limit.
- **The operation.** Where both `hello`s list the experiment, either peer MAY open a control stream whose first message is one of its messages. The other side answers with at most one message of the same `type`, and both finish the stream (§4.2, rule 2). No `transfer_id`, no consent and no files belong to it. A stream that ends without an answer says only that there is none.
- **Without it.** A peer that has not negotiated the experiment reads its message as malformed (§3.3), as with any `type` it does not know. A peer MUST NOT send it on stream 0, or inside another operation.
- **Keeping the session.** An app MAY keep a session open while nothing runs, for peers that its person knows. It still counts each operation against `max_concurrent_transfers`.

Include an app name to avoid collisions, such as `x-myapp-presence`. The prefix
`x-` counts toward the 64 ASCII characters and needs at least one character after it.
Use a distinct name for an incompatible revision. An app's experiment stays private
unless promoted (§11.1). The schema's `app_experiment` checks the name an app chooses.
Use `capability` when reading a greeting so an unknown optional name can be ignored.

### 11.8 Volunteer relays: `x-relay-list`

Anybody may run a relay for others. This experiment is how a peer learns which relays there are: a list of entries, each signed by the relay that it names. It needs no server that must stay up, because two copies of the list merge to the same result in any order. A link already names its relay (§10.1), so only the peer that chooses a relay needs the list. The other peer reads the link.

Off by default: a peer fetches no list, and dials no relay from one, unless its person turned the experiment on. It is no capability of a `hello`, because two peers never speak of it to each other.

**Where these relays stand (§5.1).** A relay from the list is public, also for a person who runs one: only the owner's own list of §5.1 makes a relay private. So a `private_only`, `direct_only` or `local_only` peer never dials one. Fetching a copy is public lookup: whoever serves it sees the address of the peer. So `local_only` and `private_only` peers fetch none.

**An entry.**

```text
{ "body": "eyJrZXkiOiI...", "sig": "5f3a..." }
```

`body` is the base64url, without padding, of a JSON object in UTF-8 of at most 1,024 bytes. The bits that the last character leaves over are 0: a `body` that decodes to the same bytes in another way is invalid. The object follows §3.2 and holds:

| Field | Rule |
| --- | --- |
| `key` | The relay's Ed25519 public key, 64 lowercase hex characters |
| `url` | Where the relay is: `https://<name>/` or `https://<name>:<port>/`, at most 255 characters. `<name>` is a host name as in §10.1, in lowercase. An IP address is refused: a peer could trust its certificate only by an exception that the entry itself asks for |
| `signed` | When the relay signed it, in seconds since 1970 |
| `expires` | When it ends, in seconds since 1970: after `signed`, and at most 21,600 s (6 h) after it |
| `limits` | Optional object. `device_rate` and `total_rate` are bytes per second, for one device and for all together. `cap_left` is the bytes that the relay still carries in its current day or month. Each is optional; one that is left out says nothing. They are what the relay claims: a peer measures (§11.8, "Choosing") |
| `roles` | Optional list of 1 to 8 codes (§3.2): what the owner offers. `"relay"` carries traffic, and `"rendezvous"` holds hints for spoken codes (§11.12). Unknown ones are ignored. **`roles` never makes an entry invalid**, because a peer that does not know the field must still merge to the same list. A `roles` that is left out, given twice or breaks its rule means `["relay"]` |

`sig` is the Ed25519 signature (RFC 8032) by `key`, 128 lowercase hex characters, over these bytes:

```text
"peerdrop x-relay-list entry v1" | 0x00 | the bytes that `body` decodes to
```

The signature covers the bytes as they are, so no peer has to write JSON in one exact form. A peer keeps `body` and `sig` as it got them, and passes them on unchanged. That keeps the fields that it does not know.

**A valid entry.** At a time `now`, in seconds since 1970, an entry is valid when all of these hold: `body` and `sig` have the forms above; the object has the four required fields, each by its rule; `expires` is greater than `signed` and at most 21,600 more; `signed` is at most `now` + 600; `now` is less than `expires`; and the signature verifies. A peer MUST NOT use, keep or pass on an entry that is not valid. A relay signs a new entry before the old one ends (recommended: every hour, with `expires` 6 h later). A relay that stops leaves the list by itself.

**A signature proves who wrote an entry, not that the relay works**, nor that it is honest. See "Reaching a relay" and "Choosing".

**The merge.** `merge(copies, now)` takes any number of copies and gives one list:

1. Take every valid entry of every copy.
2. For each `key` keep one entry: the one with the greatest `signed`; of several, the one with the greatest `expires`; of several still, the one whose decoded `body` is greatest, compared byte by byte.
3. If more than 512 are left, keep the 512 with the greatest `signed`; of equal ones, those with the smallest `key`.
4. Write them in the order of `key`.

Merging is commutative, associative and idempotent: for one `now`, any order and any grouping of the copies gives the same list, and merging a list with itself changes nothing. A peer may therefore take copies from anywhere and need not trust the place.

**A copy.**

```json
{ "type": "x-relay-list", "version": 1, "entries": [
  {"body": "eyJrZXkiOiI4NTVkZjY1NDljMDY1YmQwODc1MzIyYTcwOTE2MjE5OTAwODcyZjg2ODRmNzQ5NjY1NGZkMjY1MjIyNzU1MWVkIiwidXJsIjoiaHR0cHM6Ly9yZWxheS5leGFtcGxlLyIsInNpZ25lZCI6MTc2NjEwMjM0MCwiZXhwaXJlcyI6MTc2NjEyMzk0MH0", "sig": "658fddd5ec6737b48146a6480934429f2b9a229caea28b370d71ed955e97dfcd1e5ac24fa6afaea726f874cf79b7d7dde3ed2cf28501d02ca428d99128993d07"}
] }
```

The body of this entry decodes to `{"key":"855df6549c065bd0875322a70916219900872f8684f7496654fd2652227551ed","url":"https://relay.example/","signed":1766102340,"expires":1766123940}`.

A copy has at most 1,048,576 bytes and at most 2,048 entries. A larger one is refused whole, before it is parsed. Another `version` is refused. An entry that is not valid is passed over; the others still count. A peer keeps its own merged list, of at most 512 entries, and merges each copy into it.

**Fetching a copy.** Two sources, both by `https` with the certificate authorities that the peer trusts for the web, and without following a redirect:

- **A published file.** `GET` its URL. The answer is a copy.
- **A relay of the list.** `GET https://<relay>/.well-known/peerdrop/relays` gives the relay's merged list as a copy.

For less traffic, a peer that holds a list sends a summary and gets the difference:

```text
POST https://<relay>/.well-known/peerdrop/relays
```

```json
{ "type": "x-relay-list_have", "have": { "855df6549c065bd0875322a70916219900872f8684f7496654fd2652227551ed": 1766098740 } }
```

`have` maps at most 512 keys to the `signed` of the entry that the peer holds. The answer is:

```json
{ "type": "x-relay-list_entries", "entries": [
  {"body": "eyJrZXkiOiI4NTVkZjY1NDljMDY1YmQwODc1MzIyYTcwOTE2MjE5OTAwODcyZjg2ODRmNzQ5NjY1NGZkMjY1MjIyNzU1MWVkIiwidXJsIjoiaHR0cHM6Ly9yZWxheS5leGFtcGxlLyIsInNpZ25lZCI6MTc2NjEwMjM0MCwiZXhwaXJlcyI6MTc2NjEyMzk0MH0", "sig": "658fddd5ec6737b48146a6480934429f2b9a229caea28b370d71ed955e97dfcd1e5ac24fa6afaea726f874cf79b7d7dde3ed2cf28501d02ca428d99128993d07"}
], "want": [] }
```

`entries` are the relay's valid entries whose key is not in `have`, or whose `signed` is greater. `want` names the keys of `have` that the relay lacks or holds older; a relay MAY leave it empty. The peer MAY then send those, in a second `POST` to the same address:

```text
{ "type": "x-relay-list_entries", "entries": [ ... ] }
```

```json
{ "type": "x-relay-list_taken", "taken": ["855df6549c065bd0875322a70916219900872f8684f7496654fd2652227551ed"], "refused": { "a2cb6bf3dd9b3e056a99bddcab0549e1aedb1c5e39cacaa14ee1d99d04ad6149": "closed" } }
```

The relay answers for each entry that was valid. `taken`: it reached that relay (below) and will pass the entry on. `refused` gives the reason: `"closed"` (no connection), `"certificate"` (the checker does not trust it, or it is for another name), `"not_relay"` (it does not answer as a relay), `"wrong_key"` (it does not serve this entry's key), `"private"` (the name leads to an address that is not public), or `"busy"` (the fallback for an unknown code: ask later). A body of a `POST` has at most 1,048,576 bytes. This is also how a new relay announces itself, and how its owner learns whether it can be reached from outside.

**Reaching a relay.** A peer has reached a relay when, from another network than the relay's:

1. Its name leads only to public addresses: none that is loopback, link-local, private (RFC 1918, RFC 4193), shared (RFC 6598) or multicast. The check dials no other.
2. `GET https://<relay>/.well-known/peerdrop/relay` answers, with a certificate that the checker trusts for the web, with one valid entry whose `key` and `url` are those of the entry in question. So the owner of the name agrees to the key: nobody can list a relay of somebody else.
3. It answers as a relay: with iroh, `GET /ping` gives status 200. A checker MAY also connect as a relay client.

Anybody may run this check. **A relay MUST run it before it passes on an entry that it got in a `POST`**, and again at least once a day while it passes the entry on. **Whoever publishes a file MUST run it for each entry before each publication.** An entry in a file or in a relay's copy has thus been reached by somebody, once. A peer that will use the relay still probes it itself. A relay that checks for others bounds the work: one check at a time for one caller, a deadline (recommended: 10 s), and no more entries than its list holds.

**The first copy: a seed.**

```json
{ "type": "x-relay-seed", "version": 1, "made": 1766102400,
  "files": ["https://example.org/relays.json"],
  "relays": ["https://relay.example/"] }
```

A program ships a seed, so that a new peer has somewhere to ask. `files` are published files and `relays` are relays to fetch a copy from, at most 16 of each, each an `https` URL by the rule for `url`, a file's with any path. A seed holds no entry and no key: a seed relay carries no traffic for the peer until the peer holds a valid entry for it, which the relay itself serves. `relays` are used while `now` is less than `made` + 15,552,000 (180 days), because a home relay does not stay. `files` are used as long as the program has no newer seed.

**Choosing.** A peer gives its transport a few relays of the list, not all (recommended: at most 8), and only those whose `roles` hold `"relay"`. It SHOULD take some at random, so that no party chooses for it, and some that worked before. It takes at most two whose names lead into one IPv4 `/24` or one IPv6 `/48`. It uses a relay only after a probe reached it, and it measures: a relay that was slow with file bytes is ranked down, whatever its entry claims.

**Threats, and what answers each.**

| Threat | Answer |
| --- | --- |
| A forged or changed entry | The signature, over the exact bytes |
| An old entry sent again | It loses the merge against a newer one, and ends at `expires`, 6 h at most |
| An entry for a relay of somebody else, or for one that is not there | The reach check: the relay itself serves the entry under its name |
| One party with many keys, to be chosen often | A name and a trusted certificate for each; at most two relays in one address range; choice at random; the peer's own measurements |
| A list too big to hold | The bounds on a copy, on the list and on a body, checked before parsing |
| A relay that reads or changes file bytes | It cannot: a relay carries bytes that are encrypted between the two peers (§2.1). It sees both addresses, both endpoint ids, how much is sent and when |
| A relay that drops or slows traffic | A direct path where one exists; another relay; the peer's measurements. A transfer can be retried (§9.4) |
| A clock that is wrong | That peer finds every entry invalid, and has no volunteer relay. It still has the relays of its program |
| A check that is made to dial inside a network | Rule 1 of the reach check |

What the list does not hide: every relay on it, and every place that serves a copy, sees the address of a peer that asks.

**Schema and vectors.** [`x-relay-list.schema.json`](schema/x-relay-list.schema.json) holds the entry, its body, the copy, the seed and the messages. [`relay-list-v2.json`](fixtures/relay-list-v2.json) holds entries to take and to refuse, among them a bad signature, an expired entry and an entry signed by another key, and merges with their result for every order of the copies.

### 11.9 Small-file batching: `x-small-batch`

Sending thousands of small files one QUIC unidirectional stream at a time pays per-stream creation, header and FIN overhead for each file. `x-small-batch` packs multiple small whole files sequentially onto one data stream (`mode` `2`), while keeping every item's own BLAKE3 verification, durable commit and per-item status in `complete`.

Off by default (§4.4). A peer lists `x-small-batch` in `hello.capabilities` only when its user turned it on, and both peers MUST list it before a `mode` `2` stream is sent. A peer that does not list it behaves as in v2.0.

**Eligibility.** An item MAY travel in a `mode` `2` batch stream only if all of these hold:

1. Its offered `kind` is `"file"` (never a `dir`, `x-symlink` or unknown kind).
2. Its offered `size` is known and at most **262,144 bytes** (256 KiB, `max_batch_item`). Empty files (`size` `0`) are eligible.
3. The receiver accepted it as a whole file: `offset` omitted or `0`, no `ranges`, and not a proof-only request (§9.4).

A sender MAY mix `mode` `0`, `mode` `1` and `mode` `2` streams in the same transfer, and MAY split eligible small files across several `mode` `2` batch streams (recommended: at most 4 MiB of file bytes or 256 items per batch stream, bounded by effective `max_concurrent_streams`). Batch streams are never compressed (`flags` is always `0`).

**Stream header.** A batch stream starts with the `PDD2` header of §7.1:

```text
magic = "PDD2" | mode = 2 | flags = 0 | tid_len | transfer_id | iid_len | batch_id | offset = 0 | body_len = 2^64 - 1
```

- `item_id` in the header holds a `batch_id`: a valid id of 1 to 64 characters of `A-Z a-z 0-9 _ -` (§3.2), such as `batch-0`. It labels the batch stream for diagnostics only; it does NOT name an offered item and does NOT collide with offered item ids. The receiver routes `mode` `2` streams by `transfer_id` alone.
- `mode` `2` when `x-small-batch` is not negotiated, or with `flags` != `0`, `offset` != `0`, `body_len` != `2^64 - 1`, or an invalid `transfer_id` or `batch_id`, is a **connection protocol error** (close code `1`, §7.1).
- A valid `mode` `2` header whose `transfer_id` matches no active transfer is stopped with code `0` and its bytes are dropped (§7.1).

**Batch payload.** After the header come one or more item records, followed by a 2-byte `0x0000` end-of-batch sentinel, followed immediately by end of stream (FIN):

```text
header | record_1 | record_2 | ... | record_N (N >= 1) | 0x00 0x00 | end of stream

Each record:
  iid_len:    u16, big-endian (1 to 64; 0x0000 is the end-of-batch sentinel)
  item_id:    iid_len ASCII bytes, valid id as in §3.2
  file_len:   u64, big-endian (0 to 262,144; MUST equal the item's offered `size`)
  file_bytes: file_len raw bytes of the file
  blake3:     32 bytes, BLAKE3 digest of `file_bytes`
```

**Receiving and fail-closed rules.** The receiver reads records sequentially, commits each verified file before reading the next record, and gives every offered item its normal per-item status in `complete` (§6.8).

1. **Per-item commit.** For each record, once `file_len` bytes and its 32-byte `blake3` trailer arrive, the receiver checks that the computed BLAKE3 digest equals the trailer and equals the item's offered `blake3` (if any). On success, it applies the download mark (§9.2), applies `x-exec` if allowed (§11.4), flushes, renames to the final path, and settles that item as `"saved"` (or `"received"`). Once committed, a later error or truncation in the same batch stream MUST NOT undo it.
2. **Hash mismatch.** If the computed digest does not match the 32-byte trailer or the offered `blake3`, the receiver deletes the item's temporary file and settles that item as `"failed"` with `"hash_mismatch"`. Because `file_len` matched the offered `size` and all `file_len + 32` bytes were read, framing stays aligned and the receiver continues reading the remaining records in the batch stream.
3. **Storage or save error.** If opening, writing or committing an eligible item whose `file_len` equals its offered `size` fails with a storage or save error, the receiver MUST consume and discard any unread bytes of that record (`file_len + 32` in total, bounded by 262,176 bytes), delete any temporary file, settle that item as `"failed"` with `"storage_full"` or `"not_saved"`, and **continue reading** the remaining records on the same batch stream; already-committed items stay `"saved"`.
4. **Framing errors (protocol error, code `1`).** Any of these closes the connection with code `1`:
   - `0x0000` immediately after the header (an empty batch of 0 records);
   - `iid_len` greater than 64, or `item_id` containing bytes outside `A-Z a-z 0-9 _ -`;
   - any byte after the `0x0000` end-of-batch sentinel (the stream MUST end with FIN immediately after `0x0000`).
5. **Stopped items and policy violations.** Before reading a single byte of `file_bytes`, the receiver validates `item_id` and `file_len`:
   - **Stopped in-flight item (drain and continue).** If `item_id` names an accepted eligible item of this transfer whose `file_len` equals its offered `size` and that item was stopped by a per-item `pause` or `cancel` (either before its record header arrived or while its record was being received), the receiver MUST consume and discard any unread bytes of that record (`file_len + 32` in total, bounded by 262,176 bytes), delete any temporary file, settle (or keep) that item as `"paused"` or `"cancelled"`, and **continue reading** the next record on the same batch stream. A second record for that same stopped item is a duplicate and stops the batch fail-closed below.
   - **Item and policy violations (fail-closed stream abort).** On any violation below, the receiver MUST stop reading the batch stream immediately and stop it with code `0`, without reading `file_bytes` and without modifying any already-committed item:
     - `item_id` is unknown, or is a duplicate of an item already received or already drained in this transfer (not an in-flight stopped item seen once);
     - the item is not eligible (not a `file`, offered without `size`, offered `size` > 262,144, or accepted with `offset` > 0, `ranges`, or as a proof-only check);
     - `file_len` > 262,144 or `file_len` != the item's offered `size`.

   If the offending record named an unsettled accepted item of this transfer (such as a `file_len` mismatch or an ineligible accepted item), that item is settled as `"failed"` with `"not_received"`. Unknown or duplicate `item_id`s change no item's status. Any other accepted items not yet received remain pending for other streams or become `"not_received"` at the deadline (§3.4) or transfer end.
6. **Truncation or reset.** If the stream ends (EOF) or is reset before `0x0000`:
   - items already verified and committed stay `"saved"`;
   - if cut in the middle of an item record (after its `item_id` was claimed), its temporary file is deleted (batch items keep no partial file) and that item is settled as `"failed"` with `"not_received"` (or `"paused"` / `"cancelled"` if it was stopped);
   - items not yet seen in any stream remain pending and become `"not_received"` if no other stream delivers them.
7. **Sender source failure and per-item `pause`/`cancel`.**
   - If the sender cannot read a source file (or its size changed) before writing its record, it omits that item from the batch, finishes writing the remaining batch records, and closes the batch stream (`0x0000` + FIN, if opened) first. Only after finishing the batch stream does it open a short `mode` `0` stream (§7.6) sequentially for each unreadable item (unless the whole transfer was stopped), so effective `max_concurrent_streams` is never exceeded. If it fails mid-record, it ends the batch stream early with FIN (not reset) so already-sent records stay committed.
   - On a **per-item** `pause` or `cancel` (`item_ids` present), the sender skips any unstarted stopped items before writing them to the batch stream, and MUST NOT reset a batch stream that also carries other unstopped items. If a stopped item's record is already being written, the sender finishes writing that bounded record (at most 262,176 bytes) so framing stays aligned and earlier in-transit files and later unstopped files arrive intact. Only a whole-transfer `cancel` or `pause` resets an open batch stream.

**Vectors.** [`small-batch-v2.json`](fixtures/small-batch-v2.json) holds the mode 2 header layout, good multi-file batches, hash mismatches, mid-batch storage errors and stopped items, mid-batch truncations, duplicate and unknown items, length mismatches, oversized and ineligible items, empty batches, trailing bytes after the sentinel, invalid record ids, and bad mode 2 headers.

### 11.10 What to do with a saved text: `x-text-intent`

Text travels as a small file (§6.1). With this experiment its sender may add a hint, so that the receiving app can offer one fitting button beside the saved file. The hint does nothing by itself and gives no permission. Off by default: a peer lists `x-text-intent` only when its person turned it on, and a receiver only if it has such buttons.

One field on a `file` item, `"x-text-intent"`, holds a code (§3.2):

| Code | The button that may be offered | What pressing it allows |
| --- | --- | --- |
| `"text"` | Show | Show the text as plain text, with control characters made visible. Nothing in it runs or is drawn as markup |
| `"clipboard"` | Copy | Copy exactly these characters, once |
| `"url"` | Open link | Show the whole address, and open it only when the person confirms |

A later code offers no button, and the file is an ordinary file. On any other kind the field is malformed, whatever its code. `null` means the field is left out.

```json
{
  "type": "offer",
  "transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
  "items": [
    { "id": "1", "kind": "file", "path": "message.txt", "size": 29, "mime": "text/plain", "x-text-intent": "url" }
  ]
}
```

**The sender** adds the field only when its person chose that code for this text, the capability is negotiated, and the text fits the code by the rules below. Otherwise it leaves the field out and offers the same file: as with an execute bit and unlike a link (§11.4), a missing hint never stops a transfer. It decides again at every attempt. The field is not part of `snapshot_blake3` (§6.5), or of what makes an item match (§9.4).

**Without the capability**, a peer that implements this experiment reads the field as malformed (§4.3). A peer that does not implement it ignores the field (§3.2 rule 3).

**When a receiver may use it.** Under the three conditions of §11.4: the capability is negotiated, the offer was taken, and a token, if there was one, permits this experiment. Otherwise it drops the hint and takes the file.

**A text fits** when all of these hold for the bytes that were saved and checked against their digest. The receiver never judges by the name, and never reads a file that came to that path later:

1. The item has `mime` exactly `text/plain`, and a `size` equal to the number of bytes, from 1 to 65,536.
2. The bytes are valid UTF-8 and hold no `0x00`.
3. For `"url"`, the whole text is one address of at most 2,048 bytes: `https://`, then a name of two or more parts separated by `.`, then nothing or a path that starts with `/`. Each part is 1 to 63 lower-case ASCII letters and digits and starts with a letter; the last is 2 to 63 letters. The path holds only ASCII letters, digits, `/`, `_` and `-`. So there is no user name, port, query, fragment, escape, address of numbers, space or new line. This keeps out addresses that look like others. It does not say that the place is safe.

A text that does not fit is saved as any file, and gets no button. It is no error.

**No button before the file is saved, and nothing without a press.** The receiver never opens, copies, fetches or looks up anything by itself, also with `auto_accept`, for a paired peer, or on a device that nobody watches. A program or an agent that takes files for a person does not press the button for them. A button belongs to one saved item: it does not carry over to another item, or to a new transfer of the same one. The text, the address and what was copied stay out of logs.

**Schema and vectors.** [`x-text-intent.schema.json`](schema/x-text-intent.schema.json) holds the field. [`text-intent-v2.json`](fixtures/text-intent-v2.json) holds texts with the button each may get, among them addresses to refuse, and malformed items.

### 11.11 Holding on a chosen device: `x-peerdrop-hold`

A sender may hand a sealed file to a **holder**, a third device, and go offline before the recipient collects it. [The design](extensions/x-peerdrop-hold.md) has the whole experiment. This section has the part that is settled in bytes: three statements (permission and result signed by the recipient, proof signed by the sender), local sealing and opening, the two messages that give a permission and take it back, the three that ask a holder for room, the upload and commit, and the pick-up with its result. A **permission** lets one sender use a holder. A **proof** binds a sealed file to a placement. A **result** says how one held file ended. Below, S sends, H holds and R receives.

Off by default: a peer signs a permission only for a sender that its person chose, and takes one only where its person turned holding on. A peer lists `x-peerdrop-hold` in its `hello` only where its person turned holding on, and only with `multi_transfer`. The sender may [try directly](#direct-first) while a holder keeps its copy on standby. An app may also carry the statements in messages of its own (§11.7).

**A statement.**

```text
{ "body": "eyJwZXJtaXNz...", "sig": "5f3a..." }
```

`body` is the base64url, without padding, of a JSON object in UTF-8 of at most 512 bytes. The bits that the last character leaves over are 0. `sig` is the Ed25519 signature (RFC 8032) by the signer in the table, 128 lowercase hex characters, over these bytes:

```text
label | 0x00 | the bytes that `body` decodes to
```

| Statement | ASCII label text | Signer |
| --- | --- | --- |
| Permission | `peerdrop x-peerdrop-hold permission v1` | R |
| Result | `peerdrop x-peerdrop-hold result v1` | R |
| Proof | `peerdrop x-peerdrop-hold proof v1` | S |

Decode `body` from canonical unpadded base64url to the original UTF-8 JSON bytes (at most 512). Decode `sig` from 128 lowercase hex digits to 64 bytes. The signed bytes are the label text, one zero byte and the decoded body, with no length prefix. Forward the exact statement. Never serialize the JSON anew to verify it or take a verification key from the statement it would verify.

The object follows §3.2, and these rules are stricter, so that no two readers take it differently:

- A `seal_key` in a permission cannot be `null`.
- No field appears twice, also none that the reader doesn't know.
- Every value is text, an integer by §3.2 rule 5, or `null`. An object, a list, `true`, `false` or another number makes the statement invalid, also in a field that the reader doesn't know.
- A reader ignores a field that it doesn't know. So a new field can never narrow what a statement allows: that needs a new label.

A reader passes `body` and `sig` on as it got them, and never writes the object anew.

**Checking the signature.** The reader knows whose statement it expects, and uses that `peer_id` as the key. It never takes the key from the body. Libraries differ at the edges of Ed25519, so all of these hold:

1. The second half of `sig`, the number S, is less than the group order 2^252 + 27742317777372353535851937790883648493.
2. The key, and the first half of `sig`, the point R, are each a point in its shortest form, and neither is one of the eight points of small order.
3. `[S]B = R + [k]A` holds as it is, **without** multiplying by the cofactor 8. Here A is the key, B the base point, and k the SHA-512 of R, A and the signed bytes, modulo the group order.

A statement that breaks a rule of this section is invalid, and counts as none.

**A permission.**

| Field | Rule |
| --- | --- |
| `permission_id` | An id (§3.2). The signer takes at least 128 random bits. It gives no access |
| `recipient` | The `peer_id` that signed |
| `sender` | The `peer_id` that may use it |
| `holder` | The `peer_id` of the one holder that may be used, or exactly `any`: any holder that this sender picks. There is no default |
| `max_sealed_bytes` | The largest sealed file of one placement, at least 1 |
| `signed_ms` | When it was signed, in Unix milliseconds |
| `expires_at_ms` | When it ends: later than `signed_ms`, by at most 7,776,000,000 (90 days) |

The seven fields above are required. A permission may also carry `seal_key` as specified below. No two of the three peers are the same. A permission **covers a placement** when all of these hold:

1. `sender` is the peer that asks, as the transport proved it (§2.1).
2. `holder` is the peer that would hold the file, or `any`. The holder is never the sender or the recipient.
3. The sealed file has at most `max_sealed_bytes`.
4. By the reader's clock, `signed_ms` is at most 600,000 (10 minutes) ahead, and `expires_at_ms` is later than now. A reader that doesn't know the time refuses.

A sender checks this before it connects to a holder, and the holder before it reserves room. Both can do so while the recipient is offline. Neither can see that the recipient took the permission back, so **the recipient looks in its own records again before it takes a file**.

**A result.**

| Field | Rule |
| --- | --- |
| `hold_id` | The id (§3.2) of this placement |
| `recipient` | The `peer_id` that signed |
| `sender` | The `peer_id` of the file's sender |
| `sealed_blake3` | The digest of the sealed file |
| `outcome` | `saved`: verified and durably saved. `declined`: its person, or a rule that they set, doesn't want this file. `withdrawn`: it takes no more copies under this permission, which says nothing about the file |
| `signed_ms` | When it was signed. For display only: no reader refuses a result by its time |

Every field is required. An unknown `outcome` is invalid, and has no fallback. **Only `saved` and `declined` end the send.** After `withdrawn` it stays open, for a direct delivery or another holder that the recipient permits. A reader takes a result only if `hold_id`, `recipient`, `sender` and `sealed_blake3` all equal its own record. Then it doesn't matter who brought it. **Without a valid result a send stays open**, whatever a holder says about it. A recipient stores a result before it sends it, and never signs two for one (`sender`, `hold_id`).

**Giving a permission, and taking it back.** The recipient and the sender do this in a session of their own, whichever of the two connected. Where both `hello`s list `x-peerdrop-hold`, the operation is that of §11.7: one request as the first message of a new control stream, at most one reply, and both finish the stream. Without that, the message is malformed.

```json
{ "type": "x-peerdrop-hold", "op": "allow", "permission": { "body": "eyJwZXJt...", "sig": "5f3a..." } }
```

```json
{ "type": "x-peerdrop-hold", "op": "revoke", "permission_id": "7Qm2xV9sKfLr4TzB1nWc8A" }
```

A reply has the same `op` and a `state`:

```json
{ "type": "x-peerdrop-hold", "op": "allow", "state": "stored" }
```

| Request, from the recipient | The sender's reply |
| --- | --- |
| `allow` with `permission`, a statement | `stored` once the permission is on its disk, else `denied` |
| `revoke` with `permission_id` | `revoked` once it can't use that permission any more, also after a restart. Also for one that it doesn't have |

`op` and `state` have the form of a code (§3.2, rule 8), `permission_id` is an id, and `permission` is an object whose `body` and `sig` are text. They keep these types in every message of this experiment. A message that breaks this, or a request without the field that its `op` needs, is malformed. A peer that doesn't know an `op` finishes the stream without a reply. A reply with another `op`, or with a `state` that isn't in the table, counts as none.

The sender answers `allow` with `stored` only if all of these hold:

1. The statement is a valid permission, the peer at the other end of this session signed it, and it names this peer as `sender`.
2. By this peer's clock, `signed_ms` is at most 600,000 ahead, and `expires_at_ms` is later than now.
3. The other peer never took this ID back, and this peer has no other statement under it. The same statement again is `stored` again.
4. The other peer is one that its person knows, such as a paired one (§11.3). A stranger could fill the disk otherwise.
5. There is room. A sender keeps at least 32 live permissions of one recipient.

The sender remembers a `permission_id` that was taken back for 90 days, also one that it never had, because an `allow` can arrive after its `revoke`. It may forget the oldest beyond 64 for one recipient. For a peer that its person doesn't know it stores nothing, and still replies `revoked`. If its person ends the trust in a recipient, it forgets that recipient's permissions.

The recipient keeps these rules:

- It gives a permission only to a sender that its person chose, and names only the holders that the person chose for that sender. It signs `any` only where the person chose that too, and only while its route policy is `auto` (§5.1): under another one an unknown holder can't find it.
- An ID is on its disk as live before the statement goes out. An ID that isn't there counts as taken back.
- When it meets the sender and less than half of the life of the newest permission is left, it signs another one. A new one never names more than the person chose, and never ends after a date that the person set.
- Taking back ends **every** live permission that allows more than what is left of the person's choice, in one stored step, before anything tells the person or a peer that it is done. That is so when the person turns the sender off, turns `any` off, takes one holder away, lowers the size, sets an earlier end, or ends the trust in the sender or in a holder. The last of these ends the permissions of every sender that name this holder.
- Then it sends one `revoke` for each, and repeats it whenever it meets the sender, until the reply comes or that permission has expired. No reply leaves the outcome unknown, for `allow` too: it sends the same statement again.

**Asking a holder for room.** The sender asks the holder in a session of their own, on a new control stream for each request, as above. No file goes with it: these three messages only reserve, look and free. Each names the placement by a `hold_id` that the sender takes at random (at least 128 bits), and by the sender's own `peer_id`.

```json
{
  "type": "x-peerdrop-hold", "op": "reserve",
  "hold_id": "Zk3vN8qTyB5cRw1XuH6dPg", "sender": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "recipient": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
  "upload_id": "b7Yt0LmQe9KaVs2JfC4iRw", "sealed_bytes": 1048576, "expires_at_ms": 1800000000000,
  "permission": { "body": "eyJwZXJt...", "sig": "5f3a..." }
}
```

```json
{ "type": "x-peerdrop-hold", "op": "status", "hold_id": "Zk3vN8qTyB5cRw1XuH6dPg", "sender": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }
```

```json
{ "type": "x-peerdrop-hold", "op": "stop", "hold_id": "Zk3vN8qTyB5cRw1XuH6dPg", "sender": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }
```

A reply repeats `op`, `hold_id` and `sender`, and has a `state`. With `reserved` it also has both times:

```json
{
  "type": "x-peerdrop-hold", "op": "reserve",
  "hold_id": "Zk3vN8qTyB5cRw1XuH6dPg", "sender": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "state": "reserved", "reserve_until_ms": 1799990900000, "expires_at_ms": 1800000000000
}
```

| Request | `state` | It means |
| --- | --- | --- |
| `reserve` | `reserved` | Room is kept until `reserve_until_ms`, also after a restart |
| | `full` | No room now, for whatever reason. The same request may work later |
| | `denied` | The holder won't take this request. Asking again doesn't help |
| `status` | `reserved` | As above |
| | `unknown` | The holder has no such placement of this sender |
| `stop` | `stopped` | The room is free, also after a restart |
| | `unknown` | As for `status` |

`hold_id` and `upload_id` are ids, and `sender` and `recipient` are `peer_id`s. `sealed_bytes` is an integer of at least 1. `expires_at_ms` is the deadline: the sender's in the request, the holder's in the reply. A request without a field that its row above shows is malformed. A reply with another `hold_id` or `sender`, or `reserved` without both times, counts as none.

**How much a holder takes.** Whoever turns holding on, the person or the app, sets two totals for all senders together: the bytes, and the number of placements. The holder checks them itself, beside what its app answers. There is no default, and without both nothing is taken. Every placement that it still has counts, not only reservations.

**What the holder does with `reserve`.** The order matters, because a stranger may ask:

1. If `sender` isn't the peer at the other end of this session, holding files for others is off, which it is until the person turns it on, or `sender` was unpaired: `denied`. If its person doesn't know the sender, and taking unknown senders is off, a second switch with the same default: `denied`.
2. If it has a placement of this sender with this `hold_id`, and that has not ended: the state it has, with the same times, if all fields are the ones of the first request, `permission` letter by letter. Otherwise `denied`, and nothing changes.
3. If the sender is unknown and over a limit for unknown senders (below): `full`.
4. If `permission` isn't a valid one of `recipient` that covers this placement (above), or the deadline isn't later than now: `denied`.
5. It asks its app, which knows how much room is taken, in all and by this sender. The app says yes, `full` or `denied`, within 10 seconds. An app that sets no decision says `denied`. After 10 seconds the holder finishes the stream without a reply, and a later answer counts for nothing.
6. After a yes, in one step that no other request can enter, it makes checks 1, 2 and 4 again, because a person may have turned something off meanwhile. It removes what has ended, counts, and stores the reservation. If the new placement would go over a total, over a limit for unknown senders, or over the free room on the disk, the answer is `full`, whatever the app said: two requests may have waited for it at once, and it saw the same room for both. **It replies only after the reservation is on its disk.** If it can't store it, it finishes the stream without a reply.

It stores nothing for `full`, `denied` or no reply.

- `reserve_until_ms` is 15 minutes after that step, or the deadline if that is earlier. Neither a repeat, a `status` nor a restart moves it. A reservation has ended when that time has come, and also when it is more than 15 minutes away, because then the clock was set back. One that has ended is no placement, also while it is still on the disk: a repeat of its `reserve` is a new request, and `status` and `stop` get `unknown`.
- The deadline that it replies is the earliest of the one asked for, the end of the permission, 30 days from now and what its app sets.
- Free room on the disk is what is free now, less all bytes that are reserved and not uploaded yet. A holder that can't tell how much is free has none.
- Turning holding off frees every reservation. Turning unknown senders off frees theirs, and ending the trust in a sender frees that sender's.

**`status` and `stop`.** Only the sender of a placement gets another reply than `unknown`. `status` changes nothing. Before commit the holder keeps no record after `stop`, so a second `stop` gets `unknown`. A `reserve` that comes after that stop can get room again, which ends by itself.

**Unknown senders.** A permission doesn't protect the holder: anybody can make two keys and sign one for the other. So these limits hold too:

| For senders that the holder's person doesn't know | Limit |
| --- | --- |
| Bytes of all of them together | Set by the person or the app, as a part of the total. There is no default, and without one none is taken |
| Placements | 1 for one sender, 2 for one address, 2 for all unknown addresses together. In all 8, or half of the total number of placements if that is less, rounded down |
| Questions to the app at one time | 1 for one sender, 8 in all |
| `reserve` that reaches check 3 | 60 for one address in the hour that starts with the first |

The first two rows count every placement that the holder still has, not only reservations. The address is that of the path in use when the `reserve` comes, an IPv6 one by its first 64 bits. All senders that come over a relay, or whose address isn't known, share one address, the **unknown address**. The holder keeps addresses in memory only: that of each placement as long as it has the placement, and those of the last row in a table of fixed size, which forgets the oldest. After a restart, the address of an earlier placement isn't known, and that placement counts for no address. A reservation gives a stranger's session no longer life (§9.1).

**An app may set other limits for unknown senders.** The numbers of placements in the table are what holds without that. Half of the total number of placements stays the most in all, whatever the app sets. Each of these has no limit of its own unless the app sets one:

| For senders that the holder's person doesn't know | Counts |
| --- | --- |
| Bytes of one sender | Every placement that the holder still has, as above |
| Bytes of one address, and bytes of the unknown address | The same |
| Bytes of one address in a day, and bytes of the unknown address in a day | The `sealed_bytes` of every reservation made, in the 24 hours that start with the first |
| A fair share, on or off | Below |

- All bytes are those of the sealed files. A file fits if the sum with it is at most the limit.
- A limit for one address doesn't hold for the unknown address, which has its own.
- **A day's bytes are never given back**, neither when a placement is stopped nor when its reservation ends unused. They are counted in the same step as the reservation (check 6), so a request that gets `full` or `denied` adds nothing, and neither does a repeat that gets the state of its placement. They don't count the bytes that an interrupted upload sends again, for which the retry budget of the placement holds. Because reserved bytes count for the 24 hours even when the placement is stopped, a few senders can use up the day's bytes of the unknown address, and so of all senders that share it.
- The day's bytes are in memory only too, in a table of fixed size. It forgets a day that is over first, and then the address with the fewest bytes. It never forgets the entry of the unknown address. **They start again at zero with the holder's process**, and each process on one store has its own. The limits in all and for one sender come from the stored placements, so a restart changes nothing about them.
- **The fair share** holds while unknown senders have, without the new placement, more than half of their bytes, or more than half of their placements in all. Then a sender that has a placement gets no other one, and the limits for one address, also those for a day, count a whole network as one address: an IPv4 one by its first 24 bits, an IPv6 one by its first 48. It changes nothing for the unknown address.
- Limits that become lower end no placement. They hold for the next request.

Over any of these limits the reply is `full`, like for a holder without room. It doesn't name the limit. Repeated requests of different sizes can still show what fits at that time.

**One person can fill the places for unknown senders**, with keys and addresses made for it. The limits protect the holder's disk and the room of the senders that it knows. They don't protect unknown senders from each other.

**What the sender does.** It checks the permission itself, and stores the whole request on its disk before it sends it, so that a repeat is the same letter by letter.

- No connection, no reply in 30 seconds, or a stream that ends without a reply: the outcome is unknown. Before commit only, it may send the same request again, with growing waits, or ask another holder. Then it sends the first one `stop` when they meet, or lets the reservation end.
- It stores a `stop` before it sends it, and repeats it until `stopped` or `unknown` comes or, only before commit, the deadline is over. A `stop` can overtake a `reserve` that still waits for the holder's app. If `reserved` arrives for a placement that the sender stopped, it sends `stop` again.
- It takes a `reserved` only if `expires_at_ms` isn't later than the one it asked for. Any other counts as no reply. Both times are by the holder's clock: it can show them and plan with them, but it asks with `status` before it relies on them.
- `reserved` is no promise about a file. The sender has to stay reachable.

#### A key for one permission

All seven existing permission fields remain required. R generates a fresh independent X25519 pair for each new sealing permission. R writes exactly the 32 bytes from [SerializePublicKey](https://www.rfc-editor.org/rfc/rfc9180#section-7.1.1) as 64 lowercase hex digits in `seal_key`. Never convert a peer signing key. Keep the permission label and body cap.

| Signed body | Effect |
| --- | --- |
| No `seal_key` member | Otherwise valid permissions still work for the earlier operations. No sealing. |
| Member present with the wrong type, length or spelling | Invalid statement under §11.11. As a stricter signed-body rule than §3.2, this includes an explicit `null`. |
| Right form, but unusable key | The statement can still be valid. It cannot authorize sealing. |

Parsing 32 bytes alone does not establish usability. Before `reserve` for a file, S uses the selected HPKE suite to try a fresh encapsulation with that public key. Require success including [X25519 output validation](https://www.rfc-editor.org/rfc/rfc9180#section-7.1.4). Reject an all-zero shared secret. Discard all trial output and secrets. Do not maintain a list of bad points or reuse trial randomness. Never substitute another permission’s key.

R stores the private key and exact signed permission together in owner-only storage before giving it out. Retry with the same bytes. Renewal gets a new id and pair. Revocation or observed expiry stops work. In one durable change mark **all** permissions ended by the act and remove **all** their private keys. Do the same for an unpair or switch change that ends several. While that change is pending, refuse use. On write failure refuse use and report failure. Never report success before it is durable. Keep signed results separately. R never writes the recovered file secret F to disk.

A fast clock can irreversibly end a permission. Correcting the clock cannot restore access. S still has an open send without R’s final result. Retire a permission whose private key is lost. A replacement needs continuing consent, a new id and a fresh placement. There is no escrow. Anyone with the private key can open copies under that permission.

Exclude R’s permissions, keys and results and S’s unfinished placement records from backups where possible. On a detected restore, R invalidates restored permissions, removes the keys and requires fresh consent. S abandons unfinished placements, discards their secrets and requests `stop`. Do not resume or reissue evidence from uncertain state. The library doesn't detect that a store was restored or copied. The app has to, and then says so to the library before it does anything else with the store. Two devices that run on copies of one store can each sign a result for the same pair. An undetected rollback can revive a revoked key, lose a result or cause S to reuse abandoned sealing state.

#### Before reserve

The app must supply a source explicitly typed as an immutable snapshot or a source it guarantees cannot change. It must identify and reopen the exact version for retries. A normal mutable path alone is ineligible. The library records length, modification time and file identity where available from the open source. Compare at reopen, before resuming and at completion. Any difference or loss of the guarantee ends the placement. These checks cannot detect every mutation. If the app breaks its promise a file assembled from two versions could pass both digests.

Check the original delivery and item ids under §3.2. The name in the envelope is a single UTF-8 component of 1 to 255 bytes. Follow §6.3 rules 1–4 for its form. Reject slash, backslash, control characters, dot, double dot and drive prefixes. Never truncate, rename or normalize the **envelope name**. S checks before reserve and R on open. The saved file still follows §§6.3 and 9.2, including destination path limits and collision handling.

For a file, S first filters covering permissions to those with a usable `seal_key` and only then selects the latest expiry. With none, make no reservation for that file. All three consents and the earlier placement limits still apply.

#### The placement

Use raw bytes. U(n) is an eight-byte unsigned big-endian integer. L(b) is a two-byte unsigned big-endian byte count followed by b. Text is UTF-8 without normalization. D is the 32-byte BLAKE3 digest. Decode peer ids and digests from hex. label(word) is ASCII “peerdrop x-peerdrop-hold ”, the word, ASCII “ v1” and **one** zero byte. Concatenate without other separators.

Let P be original length, B = 1,048,576, N = max(1, ceil(P/B)) and Z = sealed_bytes = P + 16*N. Use checked integer arithmetic and 64-bit counts, including N. Check §3.2 bounds and 1 ≤ N ≤ 2^32 in **both** directions before allocation or content reads. Empty input has one tag. An exact positive multiple of B has no extra segment.

For a claimed Z > 0, set N = ceil(Z/(B+16)). Require 1 ≤ N ≤ 2^32 before subtracting. Require Z ≥ 16*N, set P = Z−16*N and verify both forward equations. S and R refuse any impossible length. H may refuse it too. Check limits, permission and space with the exact sealed length before reading.

Apply §11.11’s reply checks first. A wrong operation or identity, missing or invalid times, or a deadline later than requested counts as no reply. Follow the unknown-outcome rule. Ask with `status` before relying on H’s times. Use the accepted `expires_at_ms`, bounded by the permission. Never use `reserve_until_ms` as the file deadline.

    C = D(label("placement") | S | H | R | L(hold_id) | L(upload_id)
          | U(sealed_bytes) | U(expires_at_ms)
          | L(decoded permission.body) | decoded permission.sig)

S, H and R are each 32 bytes, even when the permission says any. Use the actual H. Take the two ids as text. The permission signature has no length prefix. S binds the source snapshot, original identity, name, modified_ms, P, C and a fresh random 32-byte file secret F in one protected durable record before producing any bytes. A new placement gets fresh ids and F. One writer owns it. An unavailable snapshot, changed input or lost, inconsistent or rolled-back record means abandon the attempt, ask H to stop and start fresh only with consent. Size, path and modification time alone prove nothing. Never encrypt changed bytes with resumed state.

Once C is recorded, **only an otherwise accepted reply** with a different placement deadline ends the attempt for a deadline change. This includes a shorter deadline and a longer one still within the original request. Stop the old placement. A new attempt needs fresh hold_id, upload_id and F. Never edit C in place. A changed reservation timer alone does not change C.

S discards F and all derived secrets on confirmation of `held` or `standby`, or when the placement ends. No more sealing follows either confirmation. A missing acknowledgment confirms neither. Keep the exact envelope and proof for any repeat.

#### The sealed file

Use [HKDF-SHA256 (RFC 5869)](https://www.rfc-editor.org/rfc/rfc5869#section-2) and [AES-256-GCM-SIV (RFC 8452)](https://www.rfc-editor.org/rfc/rfc8452#section-4). Separate keys let S seek directly to any segment. Misuse resistance gives extra protection on retry. Use established implementations.

    PRK = HKDF-Extract(salt=C, IKM=F)
    A_i = label("segment") | C | U(P) | U(N) | U(i) | last
    K_i | nonce_i = HKDF-Expand(PRK, A_i, 44)

For i from 0 through N−1, last is one byte, 01 on the last segment and 00 otherwise. Take the first 32 bytes as the key and the next 12 as the nonce. Encrypt exactly the source bytes at offset i*B, length min(B,P−i*B), with A_i as associated data. Append the 16-byte tag to each ciphertext. Concatenate in index order without headers. Segment i starts at i*(B+16). No padding, compression, gap, extra segment or trailing byte. A segment is usable only after its own tag verifies at the expected index and length. A segment alone never proves completion.

#### Evidence at EOF

S verifies EOF and computes T = D(all sealed bytes in order) and M = D(all original bytes in order). The plaintext of the envelope is exactly 512 bytes.

    F | U(P) | M | L(original delivery_id) | L(original item id) | L(name)
      | present | U(time) | zero padding

For absent modified_ms use one byte 00 and time = 0. For a present value use one byte 01 and time = modified_ms, even at the Unix epoch. Follow §6.1 for an unknown or unrepresentable time. Reject any other flag, nonzero absent time or integer outside §3.2. At most 470 bytes precede the zero padding. Check every padding byte. The fixed size hides the name length.

Use single-shot [HPKE Base, RFC 9180 section 6.1](https://www.rfc-editor.org/rfc/rfc9180#section-6.1) with DHKEM(X25519, HKDF-SHA256), HKDF-SHA256 and ChaCha20Poly1305 (0x0020, 0x0001, 0x0003). Use R's signed seal_key, info = D(label("envelope") | C | T) and empty associated data ([RFC 9180 section 8.1](https://www.rfc-editor.org/rfc/rfc9180#section-8.1)). Hash the 101 input bytes to 32 for the [RFC 9180 section 7.2.1](https://www.rfc-editor.org/rfc/rfc9180#section-7.2.1) interoperability recommendation. Use fresh encapsulation randomness. E = enc | ciphertext with lengths 32 and 528. The envelope field is E in canonical standard padded base64 (748 characters). No other length or spelling. S authenticates the envelope separately because anyone who knows the public key can encrypt to R.

S signs the proof under the label in the table above. All six fields are required.

| Field | Value |
| --- | --- |
| upload_id | The reserved upload id |
| sealed_bytes | Exact length |
| expires_at_ms | Effective placement deadline |
| context_blake3 | C in lowercase hex |
| sealed_blake3 | T in lowercase hex |
| envelope_blake3 | D(E) in lowercase hex |

The placement digest binds all three peers, hold_id and the exact permission without repeating their text in a 512-byte body. The compact body fits in 397 bytes even with a 64-byte upload id and two 16-digit integers. Persist the final envelope and proof together before releasing either. Retry with those bytes verbatim. No proof before EOF. A crash with uncertain publication and missing evidence ends the attempt. No new proof for the same placement.

#### Checking and opening

**At H.** Verify R’s permission and S’s proof against the authenticated sender and the local reservation. Rebuild C only from that reservation and the actual peers. Compare every repeated field and D(E). Check the deadline and authority. Check the actual stored length and the recorded T. Hash the resumed prefix and the bytes as they arrive, then sync the file before recording T. Commit needs no second read. R independently checks every byte at pickup. H can check the commitment but cannot tell whether the plaintext is valid. This check alone never says held or saved.

**At R.** R keys every placement and result by **(sender, hold_id)**. R never signs two results for that pair. Different senders may choose the same hold_id. This is separate from matching a direct delivery by its original identity.

Admission is unchanged. “The door shuts with the last one” still applies, even for a repeat. An H no longer admitted gets nothing. S can still ask R on their own authorized session with `status`. That operation returns only S’s matching result or `unknown` and never starts a pickup.

`present` (below) does not repeat upload_id, sealed_bytes or expires_at_ms outside the proof. They stay inside it for verification against H’s reservation. The pickup id belongs to the leg and does not replace the placement key.

##### 1. Verify the placement and recover a result

No clock or private key is needed for this stage after admission.

1. Verify the permission with R’s own public key. Check that it names R, authorizes authenticated H or `any`, and names the claimed sender. Require three distinct peers. Take S from this verified permission.
2. Verify the proof with S’s public key. Only then take upload_id, sealed_bytes, expires_at_ms and T from it. Rebuild C with those three placement fields, the exact permission, S, authenticated H, R and the presented hold_id. Check C, every repeated field, envelope framing and D(E). Verify the length equation and the permission’s signed bounds independently of the current time. Refuse a mismatch.
3. Look up (S, hold_id). If already bound, require the same H, exact signed permission, C, T and D(E). Refuse any conflict without changing the record. If a result is stored for that binding, return those exact bytes now, even after expiry, withdrawal or loss of the opening key. Never prompt, open, sign again or extend retention on a repeat.

##### 2. Decide only if there is no result

Require a known clock, §11.11 time bounds and a live placement deadline within the permission. Check the exact permission against R’s records. Enforce the design’s trust, route, size and rate limits. A limit gives `later`. If the sole failed check is that the id is no longer live, sign `withdrawn` under rule 2. A blocked route, invalid evidence or an unknown clock never earns a result.

A missing or unusable seal_key cannot authorize this placement. Only with current consent and the matching private key may R open E. Use the signed T in the hashed HPKE info. Verify ids, name, time encoding, zero padding and the length equation. Require the pickup offer to match pickup_id, verified length and T. A refusal by R’s person or a rule they chose may give `declined`. Silence gives `later`.

**Persist before replying.** At first acceptance, or upon signing any result if earlier, bind the pair to H, the exact permission, C, T and D(E). Serialize decisions for the pair and recheck the binding and result under that serialization. Store the binding durably before accepting, or together with the first result, including `declined` and `withdrawn`. Store signed bytes before sending. On write failure send no result. Follow §9.3 for recovery and rule 2 for retention through 30 days after the placement deadline.

Stream authenticated segments to a private partial, hashing ciphertext and plaintext as they pass. Verify exact end, T, M, P and current authority before any publication under §§9.2–9.4. No second full ciphertext file at R. A wrong key, mismatched field, bad tag, short read or failed final check releases no file and signs no result. Report no decryption detail to H. Discard corrupt partials. Neither seal nor open publishes a file or claims delivery on its own.

#### Hand-off to the holder

**Before sending bytes.** On reconnect ask `status` first. Only before commit, recheck permission times and repeat the exact `reserve` on the session that will carry the offer. H signals that it supports the upload by echoing `upload_id` in `reserved` or `partial`. Without that echo S sends no file. Older peers can reserve room without supporting upload. H may also give `max_rate` in bytes per second, at least 16,384. This is advice for choosing a holder. H enforces its current per-placement and aggregate limits by pacing reads, and reports actual transferred bytes including retries.

**The offer.** Start a separate §6.1 push with a fresh `transfer_id`, `delivery_id` equal to `upload_id`, and the field `x-peerdrop-hold` equal to `hold_id`. Send one seekable file with id and path both `"0"`, size exactly `sealed_bytes`, no other item metadata, pages, previews or token. Use §7.2. No compression, ranges or batching. This marker keeps a late offer out of the ordinary inbox, even after the reservation has gone. Never route an unmarked offer to private holding or a marked one to the inbox. Without negotiation the marker is malformed (§4.4).

Before `accept`, H matches the authenticated S, placement, upload id, exact offer and same-session reservation. Refuse unknown, conflicting or concurrent uploads. One attempt for each upload runs at a time, also over several processes on one store: another gets `busy`, and H declines if its store has no lock between processes. Apply the size caps of §4.5 and the route check of §5.2, step 2, as for any offer and before creating a file. Such a decline leaves the reservation unchanged. Recheck the permission including key usability, the length equations, switches, authority, effective deadline and available disk. Keep the placement charged once. Count the entire sealed length against quotas but subtract only the unwritten part from free disk. A single writer changes the reservation to a private partial durably before accepting bytes. Keep files apart from ordinary deliveries. Neither a reservation nor the upload lets a stranger make unrelated deliveries.

**Interruption.** H retains only a durable contiguous prefix. Recheck the actual bytes under §7.2 and accept from that offset with its prefix digest. S checks the same immutable snapshot and sealed prefix. A mismatch restarts at zero. A broken connection is resumable. S keeps F, the binding and any final evidence, asks for status on reconnect and resumes only with its app’s consent. A source change still ends the placement. H checks the exact length, end and §7.2 digest T and syncs the private file before reporting a transport save. Even then the placement is only `partial` until committed.

Before writing a window of at most 8 MiB, charge it against the retry budget on disk. Never charge more than the remaining file length or budget. Sync the new prefix and record the offset and actual count at the end of the window, at least once a second while writing, and at a clean interruption or finish. After a crash truncate to the recorded prefix. Keep the charge for any unfinished window so a restart cannot restore its budget.

**Commit.** Before sending `commit`, S durably records that commit may have been sent. From then on it sends only `status`, `stop` or the same `commit` for this placement. In a repeat only `standby` may differ, and only as [below](#direct-first). Never send `reserve` again. It could mask the loss of H’s record. Alongside `type`, `op`, `sender` and `hold_id`, send `upload_id`, `sealed_blake3` (T), the exact `envelope` and `proof` from sealing, and `standby`, which is false unless S tries [directly](#direct-first) meanwhile. Each request and reply fits one negotiated control frame.

H checks S and the reservation again, then checks the evidence against the local file as above. H serializes this step with stop, expiry and the writer. Only after persisting the verified file and its binding, proof, envelope, digest and effective deadline together can H reply `held`. If persistence is uncertain, give no answer. Never commit absent, incomplete, expired or stopped data. `standby` is no part of the evidence. A repeat with the same evidence gets the state that the placement has. Conflicting evidence gives `denied` and changes nothing, and so does `standby: true` at an H that doesn't support it.

| State | Reply to | Additional fields and meaning |
| --- | --- | --- |
| `partial` | `reserve`, `status`, `commit` | `upload_id`, `expires_at_ms`. No complete commitment yet. Use §7.2 to learn the actual offset. |
| `held` | `reserve`, `status`, `commit` | `upload_id`, `expires_at_ms`, `sealed_blake3`. H has the complete sealed file and evidence. |
| `standby` | `reserve`, `status`, `commit` | The same fields as `held`, and the same promise. H doesn't present the file yet. |
| `unknown` | `commit` | No placement of this sender, including one that expired. Never create one. |
| `denied` | `commit` | H refuses the commitment. A previous copy may still exist. S sends `stop` and waits for `stopped` or `unknown`. |
| `pending` | `stop` | Access blocked, cleanup unfinished. Repeat the stop. |
| `stopped` | `reserve`, `status`, `stop`, `commit` | H freed the reservation, partial or copy at S’s request. Only after commit can H repeat this answer. A repeated stop before commit gets `unknown`. |
| `dropped` | `reserve`, `status`, `stop`, `commit` | H deleted a committed copy by its own choice. |

S checks the usual reply identity and every additional field against its record. A mismatch counts as no answer. Only a matching `held` or `standby` lets S discard F and go offline. This says nothing about a recipient save. After a lost commit answer S sends the same commit again, at once or after `status` says `partial`. Both are safe, as H answers a repeat with the state that the placement has. After the durable commit note, `unknown`, `reserved` in answer to `status`, or expiry without an answer means `unconfirmed`. H may have lost the upload. An incomplete upload answers `commit` with `partial`. Do not silently place another copy.

**Cleanup and clocks.** Stop blocks new work before cancelling the writer. Remove private bytes and release the charge before acknowledging deletion. Before commit keep no stop record. Keep failed deletions inaccessible and charged. Reply `pending` to `stop` until cleanup succeeds, retry at least every 30 seconds while running and keep serving other placements. After commit keep only a terminal record through the deadline. Limit these records to the placement count configured for the room per known sender and the same count for all strangers combined. Evict the oldest first. A forgotten record gives `unknown`. Restart reconciles files and records before accepting work. Do not count an orphan as a complete file or release space that it still occupies.

Only an unused reservation is subject to the 15-minute wall-clock test. After upload starts H keeps the original deadline. If H’s clock jumps past it, H deletes the file even if the clock is later corrected. S may then see `unconfirmed`.

For each upload or held file, compare the permission’s `signed_ms` and H’s time of making the reservation with now. If either is more than 600,000 ms ahead, or time is unknown, keep the record and bytes. Answer `status` and `stop` as usual. Decline new offers with `busy` and answer a new `commit` with `partial`. A repeat of a completed commit still gets its stored answer. Recheck on each attempt and continue automatically when time is trustworthy again. No global clock watermark.

End a partial after 15 minutes of elapsed idle time. Reset it only at a new highest verified offset, never for a query, restart or replay. Persist that offset and idle time used at least once a minute while stalled and continue from them on restart. Time with H off does not count. Sleep may count depending on the system. During a restart at zero allow time to catch up while data flows, without resetting the saved idle time. Across attempts and restarts accept at most three times `sealed_bytes` in payload, including discarded retries. End an incomplete partial when that budget runs out. A complete upload at the limit can still commit.

Once commit may have reached H, S retains the placement until H gives a final answer or the app explicitly forgets it. Compute `expired` or `unconfirmed` for display when read. Never persist a clock-derived outcome for such a placement. Clock changes alone cannot revoke permission, request a stop or erase this record while writing another. A real revocation or cancellation still requests a stop. On recovery ask H for its state.

#### Direct first

S may offer the file to R itself while H gets or has its copy. A direct save needs no holder, and R's person should hear one question and not two. So H can keep a complete copy on **standby**: it has the file, and doesn't present it yet.

**Support.** An H that supports this adds `standby: true` to every `reserved` and `partial`. S sends `standby: true` only if the last of these replies for this placement had it. Without it, S keeps its `commit` back until the direct attempt is over, and then sends it with `standby: false`.

**Commit on standby.** H checks and stores a `commit` with `standby: true` like any other, stores that the file is on standby, and answers `standby`. For the deadline, the quota, `status`, `stop`, a drop and the cleanup, the placement is a held one.

**Renewal.** While its direct attempt runs, S repeats the `commit` with `standby: true` about every 20 seconds. H counts 60 seconds of elapsed time from the last one, or from its own start after a restart. So a renewal is no operation that came to nothing (§4.2). It changes nothing else: not the deadline, not the retry budget, nothing on disk.

**The end of standby.** The copy becomes held when S sends the same `commit` with `standby: false`, or when the 60 seconds are over. H stores that before it says `held` or presents the file. **A held copy never goes back to standby**: a later `standby: true` gets `held`.

What S does after its direct attempt:

| The direct attempt | S |
| --- | --- |
| R saved the file | Sends `stop`, also while the upload is unfinished |
| R's person declined it (`user_declined`) | Sends `stop`, so that they aren't asked again |
| Anything else, also no answer | Sends the `commit` with `standby: false`, or goes on with the upload |

**An unfinished upload.** When R accepts directly, S may stop feeding H. It pauses the upload (§6.6), or where `pause` isn't negotiated ends the session. Either is an interruption as above, so H keeps its partial for 15 idle minutes. A `cancel` would delete it.

**None of this is needed for safety.** H may present the file too early, or after a `stop` that got lost. R still runs one attempt at a time for this item, and gives a file that it has the result `saved` without a question and without bytes ([below](#pick-up-by-the-recipient)). The direct offer needs the `delivery_id`, the item `id`, the name, the size and the time that the envelope names. Otherwise R can't tell that both are one file, and S MUST NOT run both ways at once.

#### Several copies of one file

S may leave one file with several holders, so that it arrives although a holder is gone. Each copy is a placement of its own: its own `hold_id`, `upload_id`, file secret F, reservation, deadline, quota and state, under a permission that covers its holder. No message says that there are other copies. Each one costs a whole upload, so this is for small files. The trial uses three holders and files of up to 25 MB.

- **The app names every holder.** A peer never adds a copy by itself, also not in place of one that was refused, stopped or lost.
- Every copy is of the same snapshot, and its envelope names the same original delivery, item, name, size and time. Otherwise R can't tell that they are one file. To offer a file anew after R's person refused it, S takes a new `delivery_id`.
- S may go offline once **one** holder said `held` or `standby`. It may also wait for more.
- R runs one attempt at a time for the file ([below](#pick-up-by-the-recipient)). So a holder that sends very slowly can hold up the other copies and a direct offer from S until its deadline.
- One direct attempt counts for all copies. S renews the standby of each, and after the attempt does what the table above says with each.
- Once S has R's `saved` or `declined` for one copy, its send is over. It stores a `stop` for every other copy in one step, and sends each when it meets that holder. `withdrawn` ends only its own copy.
- What one holder says counts only for its own placement. So does a result: it names one `hold_id`, and another holder that shows it proves nothing.
- R counts every copy as a placement in [its limits for S](#pick-up-by-the-recipient).

**Every holder learns which two devices exchange a file**, its size, and when. With three holders, three devices know it. Holders that compare what they have can also tell that their copies are probably one file, by the two devices, the size and the time. A single holder can sometimes tell that R got or refused the file another way, such as through another copy, because R's result comes at once.

#### Pick-up by the recipient

S may be off. H and R meet in a session of their own, whichever of the two connected, and both `hello`s list `x-peerdrop-hold`. H starts, on a new control stream:

```json
{
  "type": "x-peerdrop-hold", "op": "present",
  "hold_id": "Zk3vN8qTyB5cRw1XuH6dPg", "sender": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "pickup_id": "Vt5nR2wLxJ8qGe0ZsKb7Ug",
  "permission": { "body": "eyJwZXJt...", "sig": "5f3a..." },
  "proof": { "body": "eyJ1cGxv...", "sig": "91c0..." },
  "envelope": "q1Zb..."
}
```

All these fields are required. `pickup_id` is an id that H takes for this placement and keeps for every retry, also after a restart. It is not the `upload_id`. `permission`, `proof` and `envelope` are the bytes that S gave.

| `state` | Additional field | It means |
| --- | --- | --- |
| `ready` | | R takes the one offer that fits this request, in this session |
| `later` | | Not now, without a reason. H tries again with growing waits until the deadline |
| `ended` | `result`, a statement | R's signed result. This placement is over |

A reply repeats `op`, `hold_id` and `sender`. Without a reply R let H do nothing, and H learns no reason: it tries again as after `later`.

**What R does with `present`.** In this order:

1. **Admission.** R goes on only if it never unpaired H, and its person knows H, a live permission names H, or a live permission says `any` while R's own route policy is `auto`. Live means that it is in R's records, has not ended and has not expired by R's clock. For any other H it finishes the stream without a reply, as for an unknown `op`, also for a repeat.
2. If its person doesn't know H, and the limit for the address (below) is reached: `later`.
3. It verifies the placement and looks up the pair (S, `hold_id`), as under "At R" above. A permission without a `seal_key`, a mismatch or a conflict with what it has gets no reply and changes nothing. A stored result is the reply, letter by letter.
4. If an attempt at this placement runs: `later`.
5. If its records and its disk prove that it saved the file of this placement (§9.3), it signs `saved`. This needs no clock, no live permission and no private key.
6. If it doesn't know the time (also a clock that shows a time before the one that it stores under "What R keeps" below), the deadline is not later than now, the permission doesn't cover the placement now, or its person ended the trust in S: no reply.
7. If S reached the limit of placements in an hour (below): `later`.
8. If the permission is not live in its records, or its private key is gone: it signs `withdrawn`.
9. If another of its limits for S is reached: `later`.
10. `ready`.

It stores a result before it replies with it. If it can't, it finishes the stream without a reply.

**The offer.** After `ready`, H makes one push in this session. It has the form of the [upload's offer](#hand-off-to-the-holder), with `delivery_id` equal to `pickup_id`. The rules there on size, metadata, compression, ranges and batching hold here too. R takes it only if the ids and `sealed_bytes` equal those of its `ready`, and only once for each `ready`. It makes the checks of §4.5 and §5.2, step 2, and step 6 above again. Then it opens the envelope. A `decline` in place of `accept` never says why the envelope didn't open: R says `unauthorized`, as for every other mismatch, and for a name that it can't write.

**One item, whichever way it comes.** The envelope names the original delivery and item. R keeps the held copy under the record of that delivery of S, as if S itself had offered this one file (§9.4). So one attempt runs at a time, for a direct transfer and for every holder together. If the record says that this item was saved with this size and digest, R takes no bytes. It signs `saved` and sends a `complete` that says `saved`. If the record has another item under these ids, or this one was cancelled for good, R declines with `unauthorized` and signs nothing. Two holders of one file seal it differently. An attempt by one can throw away the progress of the other, but never a saved file.

**Consent.** R asks its app, which gets S, H, the deadline, and the name, size and time from the envelope. The app says yes with a destination, "no", or "not now". Only "no" from a person, or from a rule that they set, is `declined`. An app that sets no decision says "not now". R signs and stores `declined` before it declines the offer with `user_declined`. Everything else has its usual reason, such as `busy`, `no_answer`, `too_large`, `storage_full` or `route_policy`, and nothing is signed. If the file was accepted before, the app hears that too, so that it doesn't ask again.

**A "no" counts for every copy.** While R's person lets S use a holder, R remembers each single file of S that the person refused, whichever way it came: also when S offered that one file itself and got `user_declined`. It knows the file by the original delivery and item ids, the name, the size and the time. When a holder brings such a file, R asks nobody. It signs and stores `declined` for that placement too, and declines the offer with `user_declined`. This comes after the check for a saved file above. R keeps the note on disk for 30 days, which is the longest that a copy from before the "no" can last. It may forget the oldest beyond 64 for one S. A later direct offer of the file is a question as ever, and accepting it ends the note.

**The bytes.** R writes down the binding and the original ids durably before `accept`. It opens each segment as it comes and writes only authenticated plaintext, to a private partial. To resume, it needs the ciphertext prefix's digest (§7.2) without having kept the ciphertext:

1. As it writes, R stores the BLAKE3 digest of each complete plaintext segment, bound to C.
2. On the next attempt it reads the partial, segment by segment, and compares each one with its digest. It goes on only up to the last complete segment that is right. A binding to another C counts for nothing.
3. It seals those same bytes again with F from the envelope, and hashes the result. `offset` is a multiple of B + 16. It never seals bytes that it didn't compare. If anything is uncertain, it starts at 0.

R ends the transfer when the permission ends, S or H is blocked, or the deadline passes, and deletes the partial. After the last byte it verifies the end, T, M and P, and checks the clock, the permission and the trust again. Only then does the file get its name, in the order of §9.3. After that the save stands, also if the permission ends a moment later. R signs and stores `saved` once its record says that the file is saved.

**The result's way.** The transport's result of the push says only how the sealed bytes went, and ends nothing. After every end of the offer H sends the same `present` again. No other message carries the result to H.

H takes a result only if it is valid for its own record (above). In one stored step it keeps the result and gives up the sealed file, which it then deletes. From then on it answers S:

| Request from S | `state` | Additional field |
| --- | --- | --- |
| `reserve`, `status`, `stop`, `commit` | `ended` | `result` |

H keeps the result until 30 days after the deadline, within the limit for terminal records above. It keeps no file and no evidence for it.

S checks the result against its own record, and stores it. H's word alone never ends a send. S may also ask R itself with `status`, in a session of the two. R answers with `ended` and `result` if it has one for this S and `hold_id`, and otherwise as a holder would, so with `unknown`. **From R, `unknown` says nothing about the file.** S must not read it as "no copy there". A stranger gets the same answer. This `status` never starts a pick-up.

`saved` wins if S ever gets two valid results. So S takes a `saved` also after `stopped`, `dropped`, `declined`, `withdrawn` or `unconfirmed`.

**Stop and deadline during a pick-up.** H lets no new pick-up start, cancels the running one (§6.7) and answers `stop` with `pending`. Once the transfer is over it asks R once more with `present`, if the session is still open. A result wins: H then answers `ended`. Otherwise it deletes the file and answers `stopped`. `stopped` says that H has no copy and delivers no more. It doesn't prove that R saved nothing. S can ask R. A restart of H during this counts as the end of the transfer. When the deadline passes, or H's person unpairs S or drops the file, H does the same. After its own deadline R signs nothing new, but `saved` for a file that it has.

**What R allows one sender.** S can make any number of holder keys and sign for each. So R counts for the S that signed the proof, over all holders and permissions together:

| For one S | Limit | Over it |
| --- | --- | --- |
| Open questions to the app | 1 | Declines the offer with `busy` |
| Placements that got `ready` and have no result. One stops counting after 15 minutes without a new byte | 8 | `later` |
| Placements that reach step 7, each counted once in the hour that starts with the first | 60 | `later` |
| Times that the person said "no" to a held file within 24 hours. The `declined` of a further copy of that file doesn't count. One that lies more than 10 minutes ahead is from a wrong clock and doesn't count | 3 | `later` for 24 hours after the last one, also after a restart |

For all H that its person doesn't know: 60 `present` from one address in an hour, counted as for `reserve`. The limits of §9.1 on sessions hold as well.

While a permission for `any` is live and the route policy is `auto`, every stranger passes step 1. All that come over a relay share one address. So one stranger can use up the 60, and for the rest of that hour every unknown holder over a relay gets `later`. A reply in place of none also tells a stranger that `any` is on.

**Several processes on one store.** What is stored holds for all of them: one result for a pair, the count of `declined`, permissions and keys, each changed under the lock of the store. The other limits above, the running attempt of step 4 and the count for an address are in memory. Each process has its own, and they start again at zero with it. A store without such a lock needs one process that answers for it.

The 15 minutes without a new byte may be counted with the clock of the device or with one that nobody can set. A clock that is set can make them shorter or longer.

**What R keeps.** For each placement that it bound: the digests that bind it, the original ids, the digest M of the file, its deadline and the result. No name, path or key. It deletes the record 30 days after the deadline, once it knows the time: when it starts, and when it binds another placement, but then at most once an hour. It may keep one longer, and as long as it does, it never binds or signs the pair again. **A clock that ran ahead must not open a pair again.** So in the same locked step, and before the records go, R stores the latest deadline among those that it forgets. This time never moves back. A clock that shows less counts as unknown in step 6, and so does any clock while R can't read the stored time. A record that went while the clock was right never causes this. A sender that signs a new proof for the same pair after the record went can still get a second result, and misleads only itself. If it signs `withdrawn` or `declined` after an attempt broke off, it forgets the segment digests at once. The partial file of that attempt stays until the usual cleanup of partials (§9.2, rule 6), because a direct transfer of S may still resume from it.

**What a signature doesn't hide.** A permission shows any reader that this recipient lets this sender use a holder. A result shows how a file ended. H can show anyone the permission, proof and placement fields. They can verify that S prepared a sealed file of this exact size for R. The result is also publicly verifiable.

**Schema and vectors.** [`x-peerdrop-hold.schema.json`](schema/x-peerdrop-hold.schema.json) holds the statement, all three bodies and the messages. [`hold-v2.json`](fixtures/hold-v2.json) holds statements to take and to refuse, among them signatures that some libraries take and others refuse, placements that a permission covers or not, statements that a peer signs itself, what a sender replies to a row of requests, and what a recipient replies to `present`.

### 11.12 Meeting by code across networks: `x-rendezvous`

§11.2 finds the device that shows a code on the local network, or by a link. This experiment finds it on another network, with no server of this project. Volunteers of the list in §11.8 each hold a short-lived **hint** that says where the device is. Both people say one code. Both devices work out from it which volunteers to ask.

**Off by default, on both sides and at the volunteer.** A device uses it only when its person turned on both `x-short-code` and this. A relay that announces itself holds hints only when its owner turned that on too. It is no capability of a `hello`. **Nobody outside this project has reviewed it** ([#169](https://github.com/Today20092/peerdrop/issues/169)). An implementation MUST keep it behind a switch that a person, or an app for its people (§11), turns on, and MUST NOT call it reviewed, proven or safe.

**Policy comes first.** Asking a volunteer is public lookup (§5.1). A `local_only` or `private_only` peer refuses this before it resolves a name or sends anything. No peer falls back from here to another service. A group can run a [directory of its own](#a-directory-of-one-group) in place of the volunteers.

**The code** has two numbers more than in §11.2:

```text
417-829-361-abandon-zebra-useful
```

- `417-829-361` is the **locator**: three numbers from 1 to 999, without zeros in front, each picked at random. Everyone may see it. The words are as in §11.2 and never go to a volunteer.
- A device reads what a person typed as in §11.2, with six parts. It takes a code with six parts only while this experiment is on.
- In the exchange of §11.2, `slot` is the last number, here 361. The joined code that makes `w` is the whole text, with all three numbers. All other rules of §11.2 hold, also its three guesses.
- On one network the same code also works without a volunteer, by its slot as in §11.2, if the listener shows itself there. A code of §11.2 keeps its one number, and never goes to a volunteer.

**A key for the meeting.** Each side makes a new transport key, uses its `peer_id` for this meeting only, and keeps the key in memory only. So neither a volunteer nor somebody who guesses a locator learns the identity that a device has elsewhere. A retry in the same process uses the same key, and resumes (§9.4). After the process ends, the other side sees a stranger and the transfer starts again: a program says so when it reports a transfer that broke off.

**No lookup service hears of this key.** Neither side publishes its own key, or looks for the other one, at a service that finds devices by their key. Whoever wrote the hint could name a relay or an address there that nobody checked.

**The hint** is a link of §10.1, at most 512 bytes long, with these limits:

- `m=push`, at most two `r` and any number of `a`, with at least one `r` or `a`. There is no token, `#`, `h` or other parameter.
- The IP address of every `a` is **public**. It is not in the table below. The host of every `r` is a name as in §10.1, with or without a dot at its end, and its path is `/` or nothing.
- The listener leaves out what does not fit. With nothing left it has no hint, and says so. It makes the hint once for each code and sends the same text everywhere.
- The caller refuses a hint that breaks one of these rules as a whole. It then resolves the name of each `r`, and refuses the hint if the name is not found or if **one** of its addresses is not public, also beside public ones.
- The caller reaches a relay of the hint **only at the addresses that it just checked**. It MUST NOT resolve the name again: not when it dials, not for another try, and not after a change of network. Capital letters and a dot at the end make no other name. The certificate of the relay is still one for the name, and the caller follows no redirect.
- A caller that reaches relays through a proxy cannot keep this, because the proxy resolves the name. It drops every `r`, and says why if nothing is left.

| Not public | |
| --- | --- |
| IPv4 | `0.0.0.0/8`, `10.0.0.0/8`, `100.64.0.0/10`, `127.0.0.0/8`, `169.254.0.0/16`, `172.16.0.0/12`, `192.0.0.0/24`, `192.0.2.0/24`, `192.168.0.0/16`, `198.18.0.0/15`, `198.51.100.0/24`, `203.0.113.0/24`, `224.0.0.0/3` |
| IPv6 | All outside `2000::/3`, and in it `2001::/23`, `2001:db8::/32`, `2002::/16`, `3fff::/20`. So an IPv4 address in the form of an IPv6 one is never public |

**Which volunteers.** Take the entries of the merged list (§11.8) that are valid at this moment and whose `roles` hold `"rendezvous"`. An entry can end while a code is shown, so check this again for each bucket. For each, with `key` as its 32 bytes, `lp` as in §8.3 and `bucket` = the seconds since 1970 divided by 600, rounded down, as 8 bytes big-endian:

```text
score = BLAKE3("peerdrop/hrw/v1\0" || lp("public") || lp(locator) || bucket || key)
```

The **ranking** of a bucket is the volunteers by score, the greatest first, compared byte by byte. Of equal ones the smaller key is first. From this ranking a device makes its **places**, from the top:

1. Resolve the name of the volunteer. Pass over it if that fails or if one of its addresses is not public. A name without an answer after a short time (recommended: 2 s) has failed: it MUST NOT cost the volunteers that were already found, or the time to ask them.
2. Give it **one network of each family**: the IPv4 `/24` of its smallest IPv4 address, and the IPv6 `/48` of its smallest IPv6 address, compared as numbers. Use every address in these two, and ignore all others, also to connect. An IPv4 address in the form of an IPv6 one never gets here, because it is not public (step 1).
3. Pass over it if an earlier place has one of these networks. One that is passed over takes no network.
4. Stop with five places, or after 15 volunteers.

So a name with addresses in two data centres still gets a place, and a name that lists the networks of many others keeps out two of them at most, one for each family. **That much is left:** a volunteer with a good rank can still take the place of the one or two whose networks it names.

**Requests.** Each is a `POST` by `https` to `https://<volunteer>/.well-known/peerdrop/rendezvous`, to an address that was just checked, with a certificate for the name that the device trusts for the web. It has the header `Content-Type: application/json`, exactly so, and no `Origin`. Body and answer are one JSON object by §3.2, at most 1,024 bytes each. A device follows no redirect, and stops reading an answer after 1,024 bytes. Anything but status 200 with a well-formed answer counts as no answer. A device does not repeat such a request in a loop: the listener asks that volunteer again in the next bucket at the earliest, and the caller when its person enters the code again.

```json
{ "type": "x-rendezvous_register", "locator": "417-829-361", "hint": "peerdrop://v2/0303030303030303030303030303030303030303030303030303030303030303?m=push&a=1.2.3.4:4000", "owner": "0101010101010101010101010101010101010101010101010101010101010101", "seconds": 600 }
```

```json
{ "type": "x-rendezvous_lookup", "locator": "417-829-361", "caller": "0202020202020202020202020202020202020202020202020202020202020202" }
```

```json
{ "type": "x-rendezvous_release", "locator": "417-829-361", "owner": "0101010101010101010101010101010101010101010101010101010101010101" }
```

`seconds` is 1 to 600. `owner` and `caller` are 64 lowercase hex characters that nobody can guess. A device MUST use another value at each volunteer, or one volunteer could speak for it at the next. It uses the same value again when it asks the same volunteer about the same code.

| Answer | Fields | Meaning |
| --- | --- | --- |
| `x-rendezvous_held` | `seconds` | The hint is held for so long. 0 after a release |
| `x-rendezvous_hint` | `hint`, `seconds` | The hint, and how long it is still held |
| `x-rendezvous_refused` | `reason` | `"taken"`: another device has this locator. `"crowded"`: another caller asked for it first. `"unknown"`: no hint is held here. `"denied"`: the access token is missing or wrong, only from a [directory of one group](#a-directory-of-one-group). `"busy"`: a limit is reached. It counts as no answer (the fallback for an unknown code) |

```json
{ "type": "x-rendezvous_refused", "reason": "crowded" }
```

**The volunteer** keeps all this in memory only:

1. A **register** for a locator that it does not hold stores the hint for `seconds`. The same `owner` with the same hint may repeat it, which sets the time again and never shortens it. Any other register for that locator is `taken`.
2. The first **lookup** that finds a hint binds the locator to its `caller`. The same `caller` gets the hint again. Any other is `crowded`. A lookup that finds nothing is `unknown` and leaves nothing behind.
3. A **release** with the right `owner` deletes the hint. The locator stays `taken` for others, and `unknown` for a lookup, until its time is over. With another `owner`, or for a locator that is not held, it is `unknown`.
4. It holds at most 1,024 locators. It answers at most 120 requests a minute in all, and 6 a minute from one IPv4 `/24` or IPv6 `/48`. Over a limit it is `busy`. Requests from its own computer count only for the limit of all, because a proxy there brings everybody.
5. For the first 600 s after it started, every register is `busy`: it may have forgotten a locator that is still in use.
6. A body that is not one of the three requests gets status 400, and one that is too long 413. A relay without this role gives 404. The volunteer refuses a hint that is longer than 512 bytes, does not start with `peerdrop://v2/`, or holds a `#` or anything but printable ASCII. The caller checks the rest.
7. It writes no locator, hint, `owner`, `caller` or address of a device to a log, a file or a status. Counts only.

**Not for web pages.** A website could ask with the addresses of its visitors, and so get around the limit for each network. So a request with an `Origin` header gets status 403, and one without exactly one `Content-Type: application/json` gets 415, before the volunteer counts it or reads its body. No answer here has `Access-Control-Allow-Origin`, and `OPTIONS` is not answered (404). A later version may let a browser client in, if it has its own answer to websites that use the addresses of their visitors.

**The listener** first makes its code, by all rules of §11.2, and then registers:

1. It works out the places for the bucket of now, and registers at the first three at once. For each that does not hold the hint it goes on with one of the other two. It gives all this 10 s (recommended: 4 s for one request). Before this it SHOULD put its places in another order, which keeps the relay of its hint apart (below).
2. If one answers `taken`, it releases what it has, and starts again with a new code. After three codes it gives up.
3. It shows the code once two volunteers hold the hint. One is enough only if its merged list has fewer than three valid entries with this role. Fewer than three **places** in a longer list are no reason for that, because one volunteer could have pushed out the others. Otherwise it releases, gives up and says so.
4. While the code works, it registers again at the places of each new bucket. A hint is never held beyond the end of its code.
5. When the code was used, ran out or was taken back, it releases the hint everywhere.

**The relay in another network.** A volunteer that holds the hint and also carries the files learns more than either job needs. So the listener puts those of its five places last that are a relay of its hint, or that have an address in the same IPv4 `/24` or IPv6 `/48` as such a relay. Here all addresses of the volunteer's name count, also those that it is not reached at. One shared network is enough. The others keep their order. So a volunteer near the relay gets the hint only if fewer than three others hold it, and a meeting does not fail for this.

- The listener looks up the name of each relay of its hint once for this (recommended: for 2 s at most). If the address of any of them is not found, or if it uses a proxy for relays or its policy forbids the lookup, it asks nobody else and goes on without the rule, for all of them. If it finds only one of two, it uses neither for the order.
- It can then tell its person whether the relay is **known to be in another network** than every volunteer that may have the hint. If it does not know, it MUST NOT say so. The caller is told nothing.
- **Another network is not another operator.** One party with servers in two networks passes, and nobody can prove that two volunteers are independent.
- **Whoever controls the DNS name of that relay decides which volunteers look near it.** They can have chosen ones put last, or hide that one is near. They cannot add a volunteer or bring one in from outside the five places, and the listener chose that relay itself.
- **This makes nobody anonymous.** The caller still asks the volunteer that was put last, which sees the address of the caller and the three numbers. And a relay sees the addresses of both devices while it carries the files.

**The caller** looks once for each time its person enters the code:

1. It takes the places of the bucket of now and of the one before. In the last 120 s of a bucket it adds those of the next one, and in the first 120 s those of two before. So two clocks may differ by 120 s.
2. It asks each of these volunteers once, all at the same time. **One deadline of 10 s holds for everything**, from the first name to the last answer.
3. It decides when all have answered, 2 s after the first hint, or at the deadline.
4. **If two answers hold different texts as hints, it stops and tries none of them.** One of them may be after the code. Its person asks for a new code. No share of §11.2 is sent.
5. With one hint, it checks it as above, drops what its policy forbids, connects, and goes on as in §11.2.
6. With no hint, it says so. If at least one volunteer was `crowded`, somebody else asked for this locator, and the people make a new code.

**Threats, and what answers each.**

| Threat | Answer |
| --- | --- |
| A volunteer that gives a false hint | The words: whoever answers there has to prove them, and gets one guess for each share, three in all (§11.2). The keys of the meeting show no identity |
| A hint that leads into a network at home | Public addresses only, checked by both sides, for names too. The caller goes only to what it checked, and asks no lookup service |
| Somebody who looks up locators | One caller for each locator, and the limits, which only slow this down (below). Who asks first gets the hint, and the addresses in it |
| One party with many volunteers | One place for each network, and an entry needs a name, a certificate and the reach check of §11.8 |
| A volunteer that repeats what it heard to another | Another `owner` and `caller` at each |

**What this does not prevent.** A volunteer that holds a hint sees the locator, the hint, the addresses of both devices and the time. One bad volunteer can stop a meeting, with a false hint or with `taken`. So can a stranger who asks for the locator first. The limits count for one volunteer, not for the ring: at 120 lookups a minute each, 100 volunteers let strangers try 0.012% of the 997,002,999 locators in ten minutes, and 512 let them try 0.06%. That makes a chosen meeting hard to find, and not impossible. **Anybody can also use up the 120 requests a minute of a volunteer**, from 20 networks. It is then `busy` for honest devices too, which treat it as lost. Who does this to all places of a locator stops the meeting. None of them can read a file or take the place of the other device without the three words. [How often two devices meet](../research-dht-rendezvous-2026-12-27.md#how-often-two-devices-meet) when volunteers fail or lists differ is measured apart.

**Once two devices are connected, each can name more addresses for a direct path, also private ones, and the transport of the other one sends UDP test packets there.** That happens before the words are proven, and it holds for every connection of this protocol.

#### A directory of one group

A group that wants no strangers in between runs one **directory** of its own. It answers the requests above, for whoever holds the **access token** of the group. All of this section holds here too, except for what follows. This is the same experiment, off by default, and nobody outside this project has reviewed it.

**One meeting, one way.** A person chooses the volunteers or one directory before the code is made or read. Both kinds of code look alike, so a program shows which one it uses. A device asks the chosen one only. It never sends a code, a token or a hint of a directory to a volunteer, or the other way round, also not when one fails.

**What a person enters** is the address of the directory and the access token. They come from the owner of the directory by a way that the group trusts, never from a code, a hint or another device's message.

- The address is `https://`, a host name as in §10.1, an IPv4 address or an IPv6 address in `[` and `]` without a zone, then at most a port and one `/`. There is no user name, path, query or fragment.
- The token is 32 random bytes, as 64 lowercase hex characters. A program makes it and lets nobody choose it. It is a secret like that of a link (§8.2): it stands in no command line, log, status or error.

**Which policy allows it.** A directory on the person's own list is private lookup (§5.1). A device decides this from its own settings, before it resolves a name or sends anything:

| Policy | Volunteers | Directory |
| --- | --- | --- |
| `auto`, `direct_only` | Yes | Yes. The system's DNS finds its name |
| `private_only` | No | At an IP address: yes. By name: only with a DNS server on the peer's own list, and only that one is asked. Without one the device refuses, because the system's DNS is public lookup (§10.1) |
| `local_only` | No | No, also at an address on the local network |

**Its address may be private**, because the person entered it. The name is resolved once for each round, and the request goes to an address that this gave. The certificate is one for the name or the address, from an authority that the device trusts for the web or that the person added for this directory.

**Requests.** Each of the three has one more field, `access`, with the token. A device sends it only to the chosen directory, after TLS with a valid certificate, and follows no redirect.

```json
{ "type": "x-rendezvous_lookup", "locator": "417-829-361", "caller": "0202020202020202020202020202020202020202020202020202020202020202", "access": "0404040404040404040404040404040404040404040404040404040404040404" }
```

**The directory** follows the rules of a volunteer, with these changes:

1. It looks at a request in this order: `Origin` and `Content-Type`, the size, whether the body is one JSON object, `access`, the limit, and then all the rest. So a wrong token gets the same answer whatever else the body holds.
2. If `access` is missing, is no text or is another token, it answers `x-rendezvous_refused` with `"denied"`, and does not count the request. It compares hashes of the tokens, in a time that does not depend on them. Given twice, `access` makes the body malformed (400).
3. Its one limit is 120 requests a minute in all. There is none for each network, because a group often shares one.
4. It serves one group with one token. It is no volunteer: it signs no entry and is on no list (§11.8).
5. A new token takes a restart. That forgets every hint, and for 600 s no new one is taken. Whoever left the group and still has the old token is `denied` from then on.

It also bounds how many connections are open and how long each may take, which holds for requests that are `denied` too.

**Both sides** know one place, so there is no ranking, no bucket to choose and no second place to go on with. The listener shows the code once the directory holds the hint. It registers again in each new bucket. `"denied"`, `"busy"` or no answer ends the meeting, and the device says which. Three codes after `taken`, one caller for each locator, the deadline of 10 s, the three guesses and the single use stay as they are.

**The hint** keeps every rule above: its addresses are public, and the key is a new one for the meeting, also in a group. What the caller's policy forbids goes first here:

1. The caller refuses a hint whose form breaks a rule, or that holds an `a` which is not public. It resolves nothing for this.
2. It drops each `r` that it may not use: all of them under `direct_only`, without relays or through a proxy, and under `private_only` each that is not on its own list. Without a DNS server on its list, a `private_only` peer drops every `r`, because it may not resolve the name.
3. With nothing left it stops and says so.
4. It resolves the name of each `r` that is left, and refuses the hint if one of the addresses is not public, also for a relay on its own list.

**A relay or a device that is only inside a VPN or a private network does not work here**: no hint can lead there. A listener with such a relay SHOULD leave it out. On one network, devices find each other as in §11.2.

**Who learns what.** The directory sees the token, the locator, the hint, both IP addresses and the times. It can stop a meeting or give a false hint, and it never sees the words. No volunteer learns anything. Whoever runs the DNS that is asked learns the name of the directory. Somebody outside the group learns that a directory is there. Their requests are `denied`, but they still take its connections and count as traffic of its relay. **So a stranger who can reach the port can use up the data cap and stop the directory until the next period.** Whoever runs one SHOULD limit who can reach its port. **Every member can do what strangers can do at a volunteer:** ask for a locator first, or use up the limits. So can a former member until the token changes.

**Schema and vectors.** [`x-rendezvous.schema.json`](schema/x-rendezvous.schema.json) holds the requests and the answers. [`rendezvous-v2.json`](fixtures/rendezvous-v2.json) holds codes, addresses, rankings, where a volunteer is reached, orders of holders, how many holders are enough, buckets, hints and messages to take and to refuse, and rows of requests with what a volunteer answers to each. `directory` in it holds the same for a directory of one group: addresses, policies, tokens, hints and rows of requests.

### 11.13 Files without a question: receive grants

A person may let one chosen, paired device leave files in one folder without a question each time. That is a **receive grant**: a record that only the receiver keeps. It adds no message, field, capability or reason, so it has no `x-` name, and the sender is told nothing about it.

**Off by default.** A receiver looks at a grant only where its person turned the experiment on. Otherwise every offer is handled as in §9.1 and §11.3. **Nobody outside this project has reviewed it** ([#181](https://github.com/Today20092/peerdrop/issues/181)), and it stands on pairing, which waits for its review too ([#169](https://github.com/Today20092/peerdrop/issues/169)). An implementation MUST keep it behind a switch that a person, or an app for its people (§11), turns on, and MUST NOT call it reviewed, proven or safe.

[The rules](extensions/receive-grants.md#the-rules) say exactly what a grant covers, and [`receive-grants.json`](extensions/receive-grants.json) holds the same decisions as cases. A receiver that uses grants MUST follow them. In short:

- **Who makes one.** Only the receiver's person, in an action of its own, for the full `peer_id` of a device that is paired now. No offer, pairing, peer or default makes or widens one. It names one folder that exists, limits for files, bytes and deliveries, and an end, which may be "until I turn it off".
- **When it is looked at.** Only where the receiver would ask its person about an `offer` from that peer, after every other check. Never for an offer that proves a token, comes after a spoken code or comes from a holder, nor for files that the receiver asked for.
- **What it does.** If it covers the whole offer, the receiver accepts it. If not, or if that cannot be told, the receiver MUST ask its person as without a grant. It MUST NOT decline an offer or take a part of it because of a grant.
- **Where from.** By default, the local network (§9.1), over a path that is open now. Only when the person explicitly chooses "from anywhere" for this device after the [four warnings](extensions/receive-grants.md#g8-the-route) may the grant cover an offer without a local path. The route policy (§5) still applies. A sender SHOULD keep to a local path that is not much slower than one over a VPN. Otherwise a local grant can leave the person to answer even when both devices are at home.
- **How it ends.** The person ends it, or pauses all of them, and its end or the end of the pairing ends it too. What runs under it is then cancelled (§6.7). Pairing again brings no grant back.
- **What it never does.** It replaces no file, opens or runs nothing, and gives no access to a share.

A receiver counts the use, and stores it durably, before `accept` leaves. So a crash can count one delivery too many, and never one too few.

## 12. Vectors

| File | Proves |
| --- | --- |
| [`control-v2.json`](fixtures/control-v2.json) | Every message and code, malformed messages, and frames that fail before parsing (§3, §6) |
| [`limits-v2.json`](fixtures/limits-v2.json) | Zero, floor, ceiling, one beyond each, `null` and left out, for every limit (§4.5) |
| [`hello-v2.json`](fixtures/hello-v2.json) | The capabilities that two lists make, those a request must stop for, and labels fit to show (§4.1, §4.3, §4.4) |
| [`experiments-v2.json`](fixtures/experiments-v2.json) | Reserved and retired names, valid app names and invalid spellings (§11.1, §11.7) |
| [`routes-v2.json`](fixtures/routes-v2.json) | All 16 pairs of policies (§5) |
| [`manifests-v2.json`](fixtures/manifests-v2.json) | The snapshot digest, for several page sizes, and bad manifests (§6.5) |
| [`data-v2.json`](fixtures/data-v2.json) | Headers, and mode 0 streams with their results (§7.1 to §7.3) |
| [`bao-v2.json`](fixtures/bao-v2.json) | Mode 1 payloads written by the `bao-tree` crate, around every boundary, and damaged ones (§7.4, §7.5) |
| [`fingerprints-v2.json`](fixtures/fingerprints-v2.json) | Fingerprints, with words that are passed over (§8.1) |
| [`tokens-v2.json`](fixtures/tokens-v2.json) | `token_id`, proofs, and proofs used in the wrong place (§8) |
| [`scenarios-v2.json`](fixtures/scenarios-v2.json) | Conversations of the baseline, for both roles: orders, cancels, close codes, and the streams of `data-v2.json` over a connection (§3 to §7). [The guide](conformance.md#write-a-runner-for-the-scenarios) explains the steps |
| [`links-v2.json`](fixtures/links-v2.json) | Links to take and to refuse, the short link for a QR code or none, the hints that each policy leaves, and links behind a web page (§10.1) |
| [`paths-v2.json`](fixtures/paths-v2.json) | Paths to take and to refuse (§6.3) |
| [`spake2-v2.json`](fixtures/spake2-v2.json) | The experiment of §11.2: key schedule, points, codes, numbers and messages. Partly published, partly self-generated. Not part of v2.0 |
| [`pairing-v2.json`](fixtures/pairing-v2.json) | The experiment of §11.3: its message, and scenarios of pairing, changed keys and unpairing. Not part of v2.0 |
| [`metadata-v2.json`](fixtures/metadata-v2.json) | The experiments of §11.4: link targets to take and refuse, malformed items, execute bits. Not part of v2.0 |
| [`compress-v2.json`](fixtures/compress-v2.json) | The experiment of §11.6: packed streams, a zip bomb and frames to refuse. Not part of v2.0 |
| [`preview-v2.json`](fixtures/preview-v2.json) | The experiment of §11.5: pictures to take and to refuse, and its messages. Not part of v2.0 |
| [`relay-list-v2.json`](fixtures/relay-list-v2.json) | The experiment of §11.8: entries to take and to refuse, and merges in every order. Not part of v2.0 |
| [`small-batch-v2.json`](fixtures/small-batch-v2.json) | The experiment of §11.9: mode 2 batch headers, multi-file streams, per-item failures, fail-closed rejections and framing errors. Not part of v2.0 |
| [`text-intent-v2.json`](fixtures/text-intent-v2.json) | The experiment of §11.10: saved texts and the button each may get, and malformed items. Not part of v2.0 |
| [`hold-v2.json`](fixtures/hold-v2.json) | The experiment of §11.11: permissions, proofs and results to take and to refuse, the edges of Ed25519, and what a sender replies to `allow` and `revoke`. Not part of v2.0 |
| [`rendezvous-v2.json`](fixtures/rendezvous-v2.json) | The experiment of §11.12: codes, the order of volunteers, hints and messages to take and to refuse, and what a volunteer answers over time. Not part of v2.0 |

[`rules-v2.json`](conformance/rules-v2.json) says which rules bind which kind of peer, and [the verification kit](conformance.md#check-a-version-2-peer) checks a peer with these files.

The schema cannot compare two fields or two messages. The `semantic` list of `control-v2.json` holds messages that pass the schema and are malformed all the same, and `not_negotiated` those that need a capability. Some rules are **lexical**: they are about the text of a frame, which is gone once it is parsed, so no schema can check them. They are a field given twice, a lone surrogate, a byte order mark, bytes that are not UTF-8, and an integer written `5.0`, `5e0` or `-0`. The `raw` list of `control-v2.json` holds them, and a peer checks them in its JSON reader. Rules between messages, such as the `next_item` of a later page (§6.5), are in the conversations of `scenarios-v2.json`. Regenerate everything with `uv run docs/protocol/fixtures/generate_v2.py`, then the conversations with `uv run docs/protocol/fixtures/scenarios_v2.py`, and the Bao file with `PEERDROP_WRITE_VECTORS=1 cargo test -p peerdrop --test v2_bao`.
