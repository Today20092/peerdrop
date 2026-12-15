# PeerDrop v1 — Open Peer-to-Peer File Transfer Protocol

- **Status:** Version 1, frozen on 2026-12-13 (§7)
- **Wire ALPN (iroh binding):** `/peerdrop/1`
- **Licence:** This specification and its conformance fixtures are dedicated to the public domain under **CC0-1.0**, and are also dual-licensed under **MIT OR Apache-2.0** at your option. Anyone may freely implement, extend, embed, or republish this specification in open-source or commercial software without restriction or attribution.

---

## 1. Overview

PeerDrop is a minimal, serverless, end-to-end encrypted protocol for transferring files, directories, and short text snippets directly between devices — on a local network or across the internet, from native apps, CLIs, embedded tools, or web browsers.

### Design goals

- **Zero required central servers:** No accounts, no vendor signaling server, no domain lock-in.
- **Trivial to implement:** A send-only client (CLI, editor plugin, script, AI agent, browser page) needs only a small JSON control handshake and raw binary data streams — no content-addressed blob store and no schema compiler.
- **LAN and internet under one protocol:** Works seamlessly via local mDNS discovery and across NATs via shareable serverless URIs/QRs.
- **Single-pass streaming:** Multi-gigabyte files, live pipes, and browser `File` streams transfer in one pass without buffering whole files in memory or hashing twice upfront.
- **Safe by default across the internet:** Unsolicited offers are accepted on LAN only when discoverable; internet transfers require an explicit capability token, paired key, or open receive session.
- **Transport-layered:** Layer 1 defines a transport-agnostic stream protocol. Layer 2 defines the normative **iroh v1** binding (used by Waft and the reference crate), while allowing other ecosystems (such as Tailcat, raw TLS/TCP, or WebRTC) to write their own Layer 2 transport binding over the exact same wire messages.

### Explicit non-goals

PeerDrop is a **transfer** protocol, not a sync or social platform. The following are intentionally excluded from PeerDrop:

- Continuous two-way folder synchronization (use Syncthing or app-specific protocols)
- Store-and-forward / offline holding relays (app-specific, e.g. Waft's `waft/control/1`)
- Contact-list or device-group replication
- Vendor web domains baked into the protocol (apps may wrap `peerdrop://` URIs in their own HTTPS links outside the spec)

---

## 2. Conformance

### 2.1 Baseline

Every implementation MUST support the baseline. Two peers that share a transport binding and implement only the baseline can always exchange files.

| Area      | Baseline requirement                                                                   |
| --------- | -------------------------------------------------------------------------------------- |
| Transport | An encrypted stream transport that authenticates both peers (§3)                       |
| Framing   | Control message framing, size limits and unknown-field rules (§3.1)                    |
| Version   | The `protocol` check (§2.3)                                                            |
| Greeting  | Acceptors answer `hello`; initiators send it only when they need it (§2.3)             |
| Transfer  | `offer`, `accept` (including selective accept), `decline`, `cancel`, `complete` (§3.2) |
| Items     | `file` and `dir` metadata and path rules (§3.2, §3.5)                                  |
| Data      | Data streams from `offset = 0`, each ending in a whole-file BLAKE3 digest (§3.3)       |
| Results   | A result for every offered item, and the cancel rules (§3.2)                           |
| Storage   | The receiver's storage limits (§3.6)                                                   |

A peer that only sends implements the sender's side of each row, and a peer that only receives implements the receiver's side.

### 2.2 Optional Features

Each optional feature has a capability string. A peer advertises in `capabilities` only what it implements, and the other peer uses a feature only after seeing its string. Either peer lists all that it implements, whichever role it has on this connection. A `challenge` belongs to the acceptor's `hello` alone.

| Capability   | Adds                                                                            | If the other peer does not advertise it                                                         |
| ------------ | ------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| `"resume"`   | The file sender can continue a file from `offset > 0`                           | The receiver requests every file from `offset = 0`                                              |
| `"fetch"`    | The acceptor answers `fetch` (pull)                                             | The initiator does not send `fetch`. It tells the user that the share cannot be opened          |
| `"token"`    | The acceptor checks capability tokens (§3.4)                                    | The initiator omits `auth`. The acceptor's policy for unknown peers applies (§3.5)              |
| `"delivery"` | The receiver remembers how deliveries ended and answers `delivery_check` (§3.7) | The sender does not send `delivery_check`. It warns that sending again may make a second copy   |
| `"text"`     | The receiver takes inline `text` items                                          | The sender MAY still offer one. The receiver leaves it out of `accept`, so it counts as skipped |

LAN discovery (`probe` and the binding's advertisement) is also optional. A peer without it is reached through a URI.

### 2.3 Version and Capability Negotiation

- **Version:** The transport binding selects the major version before any message is sent (in the iroh binding, the ALPN). `protocol` repeats it: `1` for this version. A peer that receives any other value MUST answer `decline` with `"unsupported"`, or close the connection if the message has no `decline` reply.
- **With a greeting:** The initiator sends `hello` first and waits for the acceptor's `hello`. The two `capabilities` lists then apply until the connection closes. An acceptor closes the connection on a `fetch` or `delivery_check` that comes before any `hello`. An `offer` with `auth` before `hello` is `"token_invalid"` (§3.4).
- **Without a greeting:** An initiator MAY send `offer` as its first message to save a round trip. Only the baseline then applies, with one exception: the `text` rule in §2.2. The initiator MUST NOT send `auth` or `fetch`, and the receiver MUST NOT request `offset > 0`.
- **A feature that was not negotiated:** A peer MUST NOT send a message type or field that belongs to a capability the other peer has not advertised. A peer that receives an unknown message type MUST close the connection.
- **Unknown item kinds:** A receiver MUST leave items with an unknown `kind` out of `accept`. If no item is left, it answers `decline` with `"unsupported"`.

### 2.4 Common Profiles

1. **Send-only client** (script, editor plugin): dials a receiver and sends `offer`. Needs no listener, no discovery and no persistent storage. Sends `hello` first if it holds a token.
2. **Pull-only client** (browser receiver): dials a sender's pull URI, sends `hello`, then `fetch`, and receives the files. Needs no listener.
3. **Full peer**: accepts connections, sends and receives, and implements `resume`, `fetch`, `token`, `delivery`, `text` and LAN discovery.

---

## 3. Layer 1 — Transport-Agnostic Wire Protocol

Layer 1 assumes only a **reliable, ordered, end-to-end encrypted, peer-authenticated stream transport** that exposes:

- Each peer's authenticated cryptographic identity (`peer_id`, opaque UTF-8 string defined by Layer 2; e.g. Ed25519 `EndpointId` in iroh).
- One **bidirectional control stream** opened by the connection initiator.
- Zero or more **unidirectional data streams** opened by whichever peer sends file bytes.

Layer 1 messages MUST NOT embed transport-specific addresses (such as IP sockets, relay URLs, or `iroh-blobs` hashes) inside core transfer payloads.

### 3.1 Control Stream Framing

Every message on the control stream is framed as:

```text
+-----------------------------------+------------------------------------+
| length: u32 (big-endian, 4 bytes) | payload: UTF-8 JSON (length bytes) |
+-----------------------------------+------------------------------------+
```

**Mandatory limits and forward compatibility:**

- `MAX_CONTROL_MESSAGE`: **65,536 bytes** (64 KiB) for every message without a list of items. `offer`, `accept`, `complete` and `delivery_status` MAY be up to **2,097,152 bytes** (2 MiB), because 10,000 items do not fit in less. Items with long paths can pass that limit sooner: the sender MUST then split them over several deliveries, or refuse to send them. A peer allows the larger size only while it waits for one of these messages. Receivers MUST reject frames exceeding the limit before allocating the full buffer (e.g. read in 16 KiB steps).
- **Timeouts:** Initiator MUST send the first control message promptly after opening the stream (recommended: 15–30 s). Waiting for human accept/decline uses a longer prompt timeout (recommended: 5 minutes).
- **Unknown fields:** Parsers MUST ignore unrecognized JSON object fields.
- **Integers:** Every integer in a control message MUST be from `0` to `9,007,199,254,740,991` (2^53 - 1), so that every JSON parser reads it exactly. The binary data-stream header (§3.3) keeps the full `u64` range.
- **Ids:** `transfer_id`, `delivery_id`, an item's `id` and a share's ids are 1 to 64 ASCII letters, digits, `-` or `_`.
- **Malformed messages:** A frame over the limit, a payload that is not valid JSON, a missing required field, an unknown `type`, an id or integer outside its rule, an empty `items` (an `accept` of nothing is a `decline`), more than 10,000 items, two items with one `id`, or a `text` over 64 KiB: the receiver MUST close the connection. The same goes for an `accept` that names an item twice or one that was not offered, that has an `offset` over the item's `size`, or an `offset` above `0` without `prefix_blake3`. `items` MAY be empty in one place: a `delivery_status` that remembers no result. It sends no `decline`, because it cannot trust what it read. Two things are not malformed: a path that breaks §3.5, where only that item is left out, and an `auth` whose `token_id` or `mac` has the wrong form, which is `"token_invalid"`.
- **Order on a control stream:** One control stream carries at most one accepted transfer. After a `decline` the initiator MAY send another `hello`, `offer`, `fetch` or `delivery_check` on the same stream. After an accepted transfer ends, a new one needs a new connection.
- **Ending the control stream:** An initiator MUST keep its sending side open until it has the last answer it waits for: the `complete` of an offer, or the end of a fetch. A peer that finds the stream ended during a transfer treats the connection as lost.
- **Who closes:** The file sender closes the connection once it has `complete`, with the transport's code `0`. No close code carries a meaning: the messages say it all.
- **Unknown capabilities:** Peers MUST ignore capability strings they do not recognize.
- **String encoding:** All JSON keys use `snake_case`. Every control message is a JSON object with a `"type"` discriminator field.

### 3.2 Control Messages

#### Discovery Probe (`probe` → `profile` | `refused`)

Used on LAN (or authorized checks) to fetch display metadata without starting a transfer:

```json
{ "type": "probe" }
```

If discoverable, the receiver responds and closes the stream:

```json
{
	"type": "profile",
	"protocol": 1,
	"app": "Waft",
	"device_name": "Alex's Laptop",
	"device_kind": "desktop",
	"capabilities": ["text", "resume", "fetch", "token", "delivery"]
}
```

If private or refusing discovery, the receiver responds with:

```json
{ "type": "refused", "reason": "not_discoverable" }
```

`device_kind` is one of `"desktop"`, `"phone"`, `"tablet"`, `"web"`, `"cli"`, `"service"`, or `"other"`. Unknown values MUST map to `"other"`.

#### Session Greeting (`hello` → `hello`)

Opens a session that needs optional features or a token (§2.3). The initiator sends:

```json
{
	"type": "hello",
	"protocol": 1,
	"app": "peerdrop-cli",
	"device_name": "build-box",
	"device_kind": "cli",
	"capabilities": ["text", "resume"]
}
```

The acceptor replies:

```json
{
	"type": "hello",
	"protocol": 1,
	"capabilities": ["text", "resume", "fetch", "token", "delivery"],
	"challenge": "5f1c...64-hex-chars..."
}
```

- `challenge`: 32 new cryptographically random bytes as 64 lowercase hex characters. REQUIRED when the acceptor advertises `"token"`. §3.4 says how it is used.
- The acceptor's `hello` reaches peers that have proved nothing yet. It MUST NOT include `app`, `device_name` or `device_kind` unless the acceptor would also answer that peer's `probe` with `profile`.

#### Push Transfer (`offer` → `accept` | `decline`)

Initiator offers one or more files, directories, or text snippets:

```json
{
	"type": "offer",
	"protocol": 1,
	"transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
	"delivery_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
	"sender": {
		"app": "peerdrop-cli",
		"device_name": "build-box",
		"device_kind": "cli"
	},
	"auth": {
		"token_id": "9f86d081884c7d65",
		"mac": "3b2a...64-hex-chars..."
	},
	"items": [
		{
			"id": "1",
			"kind": "file",
			"path": "release/app-v1.zip",
			"size": 52428800,
			"mime": "application/zip",
			"modified_ms": 1797080000000,
			"blake3": null
		},
		{
			"id": "2",
			"kind": "dir",
			"path": "release/empty-folder"
		},
		{
			"id": "3",
			"kind": "text",
			"text": "https://example.org/notes",
			"mime": "text/plain"
		}
	]
}
```

Field rules:

- `transfer_id`: Names one attempt. Every attempt has a new one (1–64 ASCII alphanumeric, `-`, or `_` chars; UUIDv7 or random hex recommended).
- `delivery_id`: Optional. Names what the attempts are for, in the same format. Every retry keeps it (§3.7). If it is omitted, it equals `transfer_id`, so a client that never retries can leave it out.
- `sender`: Optional display metadata for UI prompts. **Never trusted as cryptographic identity**; implementations MUST sanitize control characters and cap length (e.g. 64 graphemes).
- `auth`: Optional capability token proof (§3.4). Valid only after `hello`.
- `items`: Non-empty array (max `10,000` items). Each item has a unique `id` within the delivery (§3.1), and keeps it in every retry:
  - `kind: "file"`: `path` is a relative POSIX path separated by `/` (§3.5). `size` is an optional `u64` (`null`/omitted for live streams or unknown-length pipes). `blake3` is an optional 64-char lowercase hex BLAKE3 digest of the full file, for senders that already know it. Every data stream ends in the same digest (§3.3), so senders that stream in one pass omit it or send `null`.
  - `kind: "dir"`: Declares an empty directory so directory structure survives transfer. Non-empty directories are implied by file `path`s.
  - `kind: "text"`: Inline UTF-8 text payload (up to 64 KiB). No data stream is opened for inline text items; accepting the offer delivers them immediately.

**Receiver replies `accept`:**

```json
{
	"type": "accept",
	"transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
	"items": [
		{
			"id": "1",
			"offset": 1048576,
			"prefix_blake3": "a1b2...64-hex-chars..."
		},
		{ "id": "2" },
		{ "id": "3" }
	]
}
```

- **Selective accept:** Only item IDs listed in `accept.items` are transferred. A receiver leaves out each item whose path it refuses (§3.5). If it can take no item at all, it declines with `"unsupported"`, or answers `complete` if an earlier attempt saved some of them (§3.7). An empty `accept` does not exist. An omitted item is `skipped`, unless an earlier attempt already saved it (§3.7). `complete` gives the result of both.
- **Byte-offset resume** (only if the file sender advertised `"resume"`): The receiver asks to continue a partial file by sending `offset > 0` and `prefix_blake3`, the BLAKE3 digest of **all** of the first `offset` bytes (byte `0` up to, but not including, byte `offset`).
  - The receiver MUST compute `prefix_blake3` by reading the partial file back from storage. A digest saved earlier does not show damage that happened since.
  - A partial file belongs to one `peer_id`, `delivery_id` and item `id`. The receiver MUST NOT offer one that came from a different `peer_id`: the digest would tell this sender about another peer's file.
  - `offset` MUST NOT be greater than `size`. It MAY equal `size` when every byte arrived but the final check did not.
  - The sender hashes the first `offset` bytes of its source and compares. If the digests match, it streams from `offset`. If they differ, it MUST stream from `offset = 0`, and the receiver discards its partial file.
  - Hashing a large prefix takes time on both sides. A peer MUST NOT treat this silence as a failure while the transport still reports the connection as alive.
- **Files of unknown length:** An item without `size` cannot resume. The receiver MUST omit `offset` (or send `0`), and the sender MUST stream from `0`.

**Or receiver replies `decline`:**

```json
{
	"type": "decline",
	"transfer_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
	"reason": "user_declined"
}
```

`transfer_id` is omitted when declining a `fetch` or a `hello`, which have none.

Standard `reason` codes: `"user_declined"`, `"unauthorized"`, `"token_invalid"`, `"token_expired"`, `"token_used_up"` (§3.4), `"delivery_conflict"` (§3.7), `"busy"` (try again later), `"too_large"` (over a limit the receiver set), `"storage_full"` (not enough room), `"unsupported"`, `"internal"`. A reason that a peer does not know reads as `"internal"`.

#### Pull Transfer (`fetch` → `offer` → `accept` → Data Streams → `complete`)

Used when the **receiver** initiates the connection — such as opening a share URI in a browser tab or CLI without running a listener:

1. Receiver connects outbound, exchanges `hello` and checks that the sender advertised `"fetch"`. It then sends:

   ```json
   {
   	"type": "fetch",
   	"protocol": 1,
   	"auth": {
   		"token_id": "9f86d081884c7d65",
   		"mac": "3b2a...64-hex-chars..."
   	},
   	"delivery_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc"
   }
   ```

   `delivery_id` is optional. A receiver sends it to continue a delivery that an earlier `offer` from this sender named (§3.7).

2. Sender verifies `auth` against a **pull** token (§3.4), or matches an open share session, and replies with a normal `offer` (or `decline` with a token reason from §3.4). The sender chooses the `delivery_id`.
3. Receiver replies with `accept` (optionally choosing specific items or resume offsets).
4. Sender opens unidirectional data streams on the **same connection** and streams the accepted items, followed by `complete` from the receiver.

#### Progress, Cancellation, and Completion

While data streams are active, the control stream stays open:

- **Advisory progress** (receiver → sender, optional, rate-limited e.g. ≤ 4 Hz). It is part of the baseline and has no capability: a receiver need never send it, and every sender MUST accept it and MAY ignore it:

  ```json
  { "type": "progress", "transfer_id": "...", "bytes_done": 12582912 }
  ```

- **Cancel** (either side, until `complete` is sent or received):

  ```json
  { "type": "cancel", "transfer_id": "...", "reason": "user_cancelled" }
  ```

- **Complete** (receiver → sender, once every offered item has a result):

  ```json
  {
  	"type": "complete",
  	"transfer_id": "...",
  	"items": [
  		{ "id": "1", "status": "saved" },
  		{ "id": "2", "status": "failed", "reason": "storage_full" },
  		{ "id": "3", "status": "skipped" }
  	]
  }
  ```

After `accept`, the receiver MUST send `complete`, whatever happened to the items, unless the connection is lost. `complete` lists every item of the `offer` once. The receiver keeps the connection open until the sender closes it, or for at least 15 seconds, so that the message is not lost.

#### Item Results

| `status`      | Meaning                                                                                                                                                     |
| ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `"saved"`     | The item has its final name at its destination. A file passed every check in §3.3 first, and its bytes were flushed to storage where the system can do that |
| `"received"`  | Every byte arrived and passed the checks, but the receiver cannot see the save (a browser download)                                                         |
| `"skipped"`   | The receiver left the item out on purpose                                                                                                                   |
| `"cancelled"` | A cancel stopped the item before it was saved                                                                                                               |
| `"failed"`    | The item was not saved. `reason` says why                                                                                                                   |

An inline `text` item is `"saved"` once the receiving app has stored it or shown it. Where it stores one is the app's choice.

| `reason`          | Meaning                                                                             | The sender tries again by itself |
| ----------------- | ----------------------------------------------------------------------------------- | -------------------------------- |
| `"not_received"`  | The data stream was reset or ended early                                            | Yes, if its source is unchanged  |
| `"hash_mismatch"` | The digest did not match                                                            | Once, from `offset = 0`          |
| `"storage_full"`  | There was no room (§3.6)                                                            | No. A person decides             |
| `"too_large"`     | The item went over a limit the receiver set (§3.6)                                  | No. A person decides             |
| `"not_saved"`     | The receiver could not save it for another reason, such as a folder it cannot write | No. A person decides             |

- A peer MUST treat an unknown `status` as `"failed"`, and an unknown `reason` as `"not_saved"`.
- In a pull, the fetching peer is the one that can connect, so it is the one that tries again, under the same limits.
- A receiver MUST NOT put a local path, a saved file name or a raw system error in any message. The codes above are all it says.

**What a sender may claim.** A sender MUST base what it shows on this proof, item by item:

| The sender knows                                          | It may say                                          |
| --------------------------------------------------------- | --------------------------------------------------- |
| `"saved"`, in `complete` or `delivery_status`             | Delivered                                           |
| `"received"`, in `complete` or `delivery_status`          | Received, but not that it was saved                 |
| It sent the whole item after `accept`, and no result came | **Unconfirmed**: it may have arrived, or it may not |
| It did not send the whole item, and no result came        | Not delivered                                       |

`dir` and `text` items travel inside the `offer`, so they count as sent in full once `accept` arrives. No result says that a person opened the item.

#### Cancelling

The boundary is each item: a cancel stops what is not saved yet, and never removes what is.

1. When a peer cancels, it sends `cancel`. The file sender resets its unfinished data streams. The receiver stops reading them.
2. The receiver MUST NOT remove an item that is already saved. It MUST NOT interrupt the step that gives a file its final name: it waits for that step, then counts the file as `"saved"`.
3. The receiver decides the result, whichever side cancelled. If it had sent `accept`, it answers with `complete`: saved items are `"saved"`, the rest `"cancelled"`. If every item was saved first, the delivery arrived, and both sides say so.
4. The receiver deletes the partial files of cancelled items.
5. After `accept`, a sender MUST NOT report "cancelled" until `complete` arrives. It waits up to 15 seconds and keeps the connection open meanwhile. With no answer, items it sent in full are unconfirmed, and the others are cancelled.
6. Before the sender has seen `accept`, its cancel takes effect at once. It keeps the connection until the receiver ends its side, or for 1 second, so that the `cancel` is not lost. If `accept` or `complete` still arrives before it closes the connection, rule 5 applies instead. If the receiver had not sent `accept` either, it drops the offer and sends nothing. One gap remains: if `accept` itself was lost on the way, the receiver may have saved something.
7. A `cancel` that arrives after `complete` was sent changes no result, but the receiver still deletes the partial files. Streams have no order between them, so a data stream's reset can arrive before the `cancel` that caused it. A sender that sent `cancel` therefore reads `"not_received"` as `"cancelled"`. A receiver MAY wait a moment (recommended: 1 s) for that `cancel` before it calls the item `"not_received"`. The receiver reads a `cancel` that has arrived even if the sender has closed the connection since. If the `cancel` itself was lost, the partial files stay until the limits of §3.6 remove them.

### 3.3 Data Stream Framing

Each accepted `file` item is sent on its own **unidirectional data stream** (parallelism up to 4 concurrent streams is recommended; receivers MUST support at least 1 and MAY bound concurrency via transport stream limits).

Binary header at the start of every data stream:

```text
+-----------------+------------+--------------------+------------------+
| magic: 4 bytes  | flags: u8  | tid_len: u16 (BE)  | transfer_id ...  |
+-----------------+------------+--------------------+------------------+
| iid_len: u16    | item_id ...| offset: u64 (BE)   | body_len: u64    |
+-----------------+------------+--------------------+------------------+
| raw file bytes ...                                | trailer: 32 B    |
+---------------------------------------------------+------------------+
```

Field definitions:

- `magic`: ASCII `"PDD1"` (`0x50 0x44 0x44 0x31`, PeerDrop Data v1).
- `flags`: Reserved (`u8`). Senders MUST send `0`. Receivers MUST reject any other value.
- `tid_len` + `transfer_id`: UTF-8 bytes matching the accepted `transfer_id`.
- `iid_len` + `item_id`: UTF-8 bytes matching an accepted file item's `id`.
- `offset`: Big-endian `u64` byte offset where this stream begins (`0` for a fresh file or when resuming was rejected due to a changed source file; otherwise matches `accept.items[i].offset`).
- `body_len`: Big-endian `u64` exact byte length of the raw file slice being sent (`size - offset`; REQUIRED when the offer gave `size`), OR `0xFFFF_FFFF_FFFF_FFFF` (`u64::MAX`) when streaming an unknown-length source (e.g. `stdin` pipe).
- **Raw file bytes:** Streamed immediately after the header with zero chunk framing overhead.
- **Trailer:** The raw 32-byte BLAKE3 digest of the **whole file**, from byte `0` to the last byte, sent right after the file bytes and before stream `FIN`. It covers the whole file even when `offset > 0`.
  - The sender feeds one hasher with the bytes it reads, in order. For a resumed file, the hasher that checked `prefix_blake3` continues with the bytes being sent. No part of the file is read twice, so pipes and browser `File.stream()` sources work.
  - When `body_len == u64::MAX`, the receiver holds back the last 32 bytes it has read until stream `FIN`. Those bytes are the trailer.

**Receiver verification:**

1. The receiver computes the BLAKE3 digest of the whole reconstructed file. For a resumed file, it continues the hasher that produced `prefix_blake3`.
2. The digest MUST equal the trailer, and also the offer's `blake3` when one was given. The stream MUST end with `FIN` directly after the trailer, and a known `body_len` MUST match the bytes received.
3. Only then may the receiver give the file its final name or report `"saved"`. Until then, the file keeps a temporary name.
4. On a digest mismatch, the receiver MUST delete the partial file and report `"hash_mismatch"`. A later attempt starts from `offset = 0`.
5. A receiver that cannot hold the file back, such as a browser piping into a download, MUST make the download fail on a mismatch instead of letting it finish.

A stream that is reset, or that ends early, is not a mismatch. Its result is `"not_received"`, also when the whole connection is lost. The receiver MAY keep those bytes as a partial file for a later resume if the item has a `size` and the transfer was not cancelled (§3.2). A sender whose source file can no longer be read, or no longer has the offered `size`, MUST reset the stream.

**One stream per file:** The sender opens exactly one data stream for each accepted file, even if it then has to reset it. A reset can overtake the header, so the receiver may not learn which file it was for. Once as many streams have ended as files were accepted, each file that still has no result is `"not_received"`. Every stream counts, also one for an unknown item or a second one for the same item; the receiver drops its bytes.

### 3.4 Capability Tokens (`"token"`)

A capability token gives CLIs, scripts, embedded apps or browser sessions limited access that can be revoked, with no pairing step. The **issuer** creates the token and accepts connections. The **holder** connects and proves that it has the token.

**One token, one grant.** The issuer fixes the grant when it creates the token:

| Grant  | Operation it allows | Target                                          |
| ------ | ------------------- | ----------------------------------------------- |
| `push` | `offer`             | One destination folder, or the issuer's default |
| `pull` | `fetch`             | One share                                       |

- A token MUST NOT carry both grants. A token that lets someone send into a folder never lets them read from it.
- The grant and its target MUST NOT change after the token is issued. A different target needs a new token.
- The issuer reads the grant, target and limits from its own record, never from the holder's message. If a `push` path resolves outside the target folder, the issuer MUST refuse that item (§3.5).

**Secret and ID:**

- **Secret:** 32 cryptographically random bytes, written as unpadded base64url with the prefix `pdt_` (47 characters).
- **`token_id`:** The first 8 bytes of `BLAKE3("peerdrop/token-id/v1\0" || token_secret_bytes)`, as 16 lowercase hex characters. It lets the issuer find the record. It proves nothing on its own.
- The issuer needs the secret to check a proof, so it MUST store it as it would store a password or private key.

**Proof (`mac`).** The secret is never sent. The holder proves that it has it for this session only:

```text
mac = BLAKE3_keyed(
  key = token_secret_bytes,
  msg = "peerdrop/auth/v1\0"
        || lp(challenge)          32 raw bytes from the issuer's hello
        || lp(issuer_peer_id)     UTF-8, as authenticated by the transport
        || lp(holder_peer_id)     UTF-8, as authenticated by the transport
        || lp(operation)          "offer" or "fetch"
)

lp(x) = length of x in bytes as u16 big-endian || x
```

The result is written as 64 lowercase hex characters. The key is unique to one token, so the proof also covers that token's grant and target.

**Challenge rules:**

- The issuer creates a new `challenge` for every `hello` it answers, and keeps it only for that control stream.
- One challenge is good for one proof. The issuer MUST discard it when the first message with `auth` arrives, whether or not the proof is correct.
- A holder that needs another proof sends `hello` again on the same control stream and uses the new challenge.
- The challenge is an ordinary message field, so it works the same way on every transport binding.

**Checking a proof.** The issuer MUST take these steps in order:

1. If this control stream has no unused challenge, decline with `"token_invalid"`.
2. Discard the challenge. Find the record for `token_id`. If there is none, decline with `"token_invalid"`.
3. Compute `mac` using the received message's own type as `operation`, and compare in constant time. If it differs, decline with `"token_invalid"`.
4. If the grant does not allow this operation, decline with `"token_invalid"`.
5. If the token has expired, decline with `"token_expired"`.
6. If the token has `max_uses`, find or reserve a use, as described below. If there is none, decline.
7. Apply the token's policy.

Unknown, revoked and wrong-operation tokens all get the same answer, so a peer cannot learn which tokens exist.

**Limits the issuer can set:**

- `policy`: `"ask"` (still prompts the user, even over the internet) or `"auto_accept"` (accepts without a prompt). It applies to both grants.
- Optional `expires_at`, `max_uses` (for example `1` for a one-time link) and a `label` for people.
- **Revoking:** The issuer deletes the record. Every later proof fails. The issuer SHOULD also cancel transfers that the token started and that are still running. An attempt that still waits, for a person or for another attempt, is declined with `"token_invalid"`, whatever the person answers later.
- **Expiry** is checked when a proof arrives. A transfer that was already accepted MAY finish. Continuing it on a new connection needs a new proof, so it fails after expiry.

**Counting uses (`max_uses`).** A use belongs to one delivery: the token, the holder's `peer_id` and the `delivery_id` together (§3.7). It does not belong to a connection or an attempt.

| State      | When                                                                                                                 |
| ---------- | -------------------------------------------------------------------------------------------------------------------- |
| Reserved   | The proof passed and a use is free. For `offer`, before the person is asked. For `fetch`, before the `offer` is sent |
| Spent      | The transfer is accepted: just before the issuer sends `accept` (`push`), or when `accept` reaches it (`pull`)       |
| Given back | A reserved use whose attempt ended before that: declined, cancelled, timed out or disconnected                       |

- **Reserving is atomic.** Reserved and spent uses together MUST NOT exceed `max_uses`. When two deliveries race for the last use, one gets it.
- **No free use:** The issuer declines with `"token_used_up"` when every use is spent, and with `"busy"` when one is only reserved and may come back.
- **A spent use is never given back,** even if the delivery then fails. The holder continues the same delivery on the use it already has. A `pull` issuer cannot know what a holder kept, so a use that waited for `complete` would let a one-time link be downloaded without end.
- **Inline text in a `pull` share** is readable in the `offer` itself. The use is then spent just before the issuer sends that `offer`. The `offer` can be lost, and the holder then does not know its `delivery_id`. So when a `fetch` without a `delivery_id` comes from a `peer_id` whose last `offer` on this token was never answered, the issuer offers that delivery again on the same use. A `decline` is an answer: the holder has read the text, so the use stays spent.
- **Continuing:** An attempt at a delivery that has a spent use needs no other use. It still needs a new proof, so it fails once the token has expired or been revoked. Its items MUST match the delivery's (§3.7). Otherwise the issuer declines an `offer` with `"delivery_conflict"`, and treats a `fetch` as a new delivery.
- **Saved once:** A `push` issuer keeps each item's result with the spent use, even if it does not advertise `"delivery"`. It answers a repeat as §3.7 says and never saves a `"saved"` or `"received"` item again. Without this, one use could fill the disk.
- **Restarts:** The issuer MUST store a spent use, with what it needs to match every item, before it sends `accept` or any content. It keeps that for as long as the token exists. A reserved use need not survive a restart.
- A holder that connects with a new `peer_id` cannot continue its delivery. It needs another use.

### 3.5 Security, Path Sanitization, and Abuse Protection

1. **Default WAN vs. LAN policy:**
   - **LAN (local subnet / mDNS-verified peer):** Receivers in `everyone` discoverability mode accept `probe` and `offer` from unknown peers and prompt the user. Receivers in `contacts_only` or `off` refuse unknown peers.
   - **Internet (WAN / relayed / non-LAN):** Receivers MUST refuse unsolicited `offer` messages from unknown peers by default (`decline` with `"unauthorized"`, or silently close) unless the sender holds a valid **Capability Token**, is an already **paired peer** (§5.1), or targets an explicitly open receive session.
   - **Telling them apart:** A peer is on the LAN if one path of the connection goes straight to a private, link-local or loopback address. A relay never counts, nor does a VPN's shared range such as `100.64.0.0/10`. A receiver SHOULD also want the address to be on a network that it is attached to, and that is no VPN or tunnel. A connection opens on the first path that answers, which can be the VPN's, and finds the others later. So a receiver SHOULD wait for a local path (recommended: up to 6 s) before it refuses a `probe`, or an `offer` without `auth`, as one from the internet. A local path that was open and closed again still counts: iroh keeps only the path it prefers, which can be the VPN's, and may close the local one within a millisecond.
2. **Path sanitization:** A receiver MUST NOT write to an `item.path` as it stands if one of these is true. For the first three it leaves the item out of `accept`. For the last two it MAY save the item under another name instead; the result is then still `"saved"`, as no message names a saved file. The path:
   - Is empty, exceeds 1,024 UTF-8 bytes, or contains NUL or ASCII control characters (`0x00..=0x1F`, `0x7F`)
   - Starts with `/` or `\`, contains `\` as a path separator, or contains a drive prefix (e.g. `C:`)
   - Contains an empty, `.` or `..` path segment
   - Is a name the receiver's system cannot hold or reads as something else, such as `CON`, `a.txt:x` or a name ending in a dot or space on Windows
   - Collides case-insensitively with another item in the same transfer or an existing destination file (follow the host's conflict policy, e.g. prompt keep-both / replace, never silently overwrite).
3. **Resource caps:** Enforce per-peer connection rate limits, `MAX_CONTROL_MESSAGE`, max `10,000` items per offer, and the storage limits in §3.6.

### 3.6 Storage Limits

These rules bind the receiver. They hold for what a peer **sends**, not only for what its offer says.

1. **Before `accept`:** The receiver adds up the sizes of the items it would accept. It subtracts the partial files it will resume, and adds any second copy it needs, such as a temporary file on another drive. It declines with `"storage_full"` if that does not fit, and with `"too_large"` if it is over a limit the receiver set. It MAY accept fewer items instead. A total that overflows `u64` is `"too_large"`.
2. **One budget:** The receiver holds that room for the transfer. Transfers that share a drive share one budget, so two that fit only alone MUST NOT both start. Bytes already written are not counted twice. The room is released however the transfer ends.
3. **Known size:** The receiver MUST NOT write past the offered `size`. A `body_len` other than `size - offset` fails the item with `"not_received"` before any byte is written.
4. **Unknown size:** The receiver MUST apply a limit while the bytes arrive: its own limit if it has one, and the room that is left in the budget. It takes room from the budget in steps as the file grows. The 32-byte trailer does not count. A file exactly at the limit is accepted. One byte more is not.
5. **When a limit is reached or a write fails:** The receiver stops reading that data stream and fails the item with `"storage_full"`, `"too_large"` or `"not_saved"`. Saved items and files that were already there stay as they are. Items that still fit MAY continue. The transfer ends with `complete` as usual.
6. **Partial files:** A partial file MUST NOT look like a finished one. The receiver deletes it if it cannot resume, which includes every file of unknown size and every file that failed with `"storage_full"`, `"too_large"` or `"not_saved"`. It MUST limit how many it keeps and for how long (recommended: the newest 32 transfers, for 7 days), also after a crash.
7. **Free space the system cannot report** is not a reason to decline. Rule 5 covers the failed write.

### 3.7 Deliveries, Retries and "Did It Arrive?"

A connection can drop after the receiver saved the files and before `complete` arrives. The delivery ID lets the sender find out, and lets it try again without a second copy.

**What identifies a delivery.** On the receiver, it is the sender's `peer_id` and the `delivery_id` together. The `peer_id` comes from the transport, so no peer can ask about or continue another peer's delivery. A sender that wants to retry or ask later MUST keep its key. `delivery_id` is not an optional feature: a sender MAY always send it, and a receiver without `"delivery"` ignores it, except to count token uses (§3.4).

**A delivery stays with its target.** Its record also says where it was offered to: the target of the token, or no token. An attempt that reaches another target with the same `delivery_id` is declined with `"delivery_conflict"`. Otherwise the answer "saved" would speak of a folder that never got the files. A newer token for the same target continues the delivery. No token is a target of its own, even where those files end in the same folder.

**The items stay the same.** The first offer fixes the items of a delivery. A retry offers all of them, or only some, such as those that failed. An offered item matches when its `id`, `kind`, `path`, `size`, `modified_ms` and `text` equal those of the first offer, and `blake3` too if both offers gave it.

- If a source file changed, the sender MUST use a new `delivery_id`.
- If the receiver remembers the delivery and any offered item does not match, it MUST decline with `"delivery_conflict"`. An `id` that the first offer did not have does not match either. It never reports a changed item as delivered. Without `blake3`, a receiver cannot notice new bytes behind the same path, size and time, so this depends on the sender's rule above.

**What the receiver remembers.** A peer that advertises `"delivery"` MUST keep the result of every item of a delivery it accepted:

- Before it sends `accept`, it stores what it needs to match every offered item. A crash later then never turns a valid retry into a conflict.
- For each result, the order is: save, remember, then reply. It SHOULD remember each item as it is saved. If it crashes in between, the delivery or item is unknown, and that is a valid answer.
- `"saved"` and `"received"` are final. A later failure or cancel never replaces them.
- It MUST NOT keep file names, paths or text. A digest of the fields above is enough to match items.
- It MAY forget old deliveries (recommended: keep 500, for 30 days) and decide not to remember very large ones.

**One attempt at a time.** From the moment an `offer` or `fetch` arrives, the acceptor handles one attempt per delivery, whether it remembers the delivery or not. A second attempt waits until the first has ended, or is declined with `"busy"`. After a crash, the first may be a dead connection that the transport has not given up yet (30 s in iroh), so a receiver that waits SHOULD wait longer than that, and a sender SHOULD treat `"busy"` as a reason to try again. So an item is never saved twice at the same time, and an attempt that ends never gives back a use that another attempt relies on.

**A retry of a delivery the receiver remembers:**

1. The attempt passes the same checks as any other offer, including its token.
2. If every offered item is already `"saved"` or `"received"`, the receiver answers the `offer` with `complete` straight away. It asks nobody and saves nothing.
3. If nothing is left that it can take, because it refuses the other items, it also answers with `complete`: those are `"skipped"`.
4. Otherwise it handles the remaining items as a normal offer. `accept` leaves out those that already arrived, and `complete` reports them with their remembered result.

A sender that reuses a `delivery_id` MUST therefore accept `complete` as the answer to `offer`.

**Asking (`delivery_check` → `delivery_status`).** After `hello`, the file sender MAY ask a peer that advertised `"delivery"`:

```json
{
	"type": "delivery_check",
	"delivery_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc"
}
```

```json
{
	"type": "delivery_status",
	"delivery_id": "0194f1c2-8a7b-7e10-9c3d-123456789abc",
	"state": "ended",
	"items": [
		{ "id": "1", "status": "saved" },
		{ "id": "2", "status": "failed", "reason": "storage_full" }
	]
}
```

| `state`     | Meaning                                                                      |
| ----------- | ---------------------------------------------------------------------------- |
| `"ended"`   | No attempt is running. `items` holds the remembered results                  |
| `"active"`  | An attempt is still running. The sender asks again later. `items` is omitted |
| `"unknown"` | The receiver has no record. `items` is omitted                               |

A `state` that the sender does not know reads as `"unknown"`.

- Asking only reads. It never starts a transfer, asks a person or changes a record, and it needs no token.
- `"unknown"` does not mean "never arrived": the receiver may have forgotten. The same holds for an item that `"ended"` leaves out: the receiver crashed before it could note it. The sender keeps showing unconfirmed.
- A delivery that the asking peer did not send is `"unknown"`, so the answer reveals nothing about other peers. So is one that the asked peer sent itself.

**When a sender tries again:**

- If any item is unconfirmed, it asks first, and it asks or retries only with the same `peer_id`. If the answer is `"unknown"`, or leaves that item out, or the receiver lacks `"delivery"`, a person decides, after a warning about a possible second copy.
- If the connection was lost and no item is unconfirmed, it MAY retry by itself, with growing waits and one attempt at a time.
- It MUST NOT retry items by itself that were skipped or cancelled, or after the offer was declined with `"user_declined"`. After either side cancelled, it MUST NOT retry any item of that delivery by itself. A person may start any of these again, under the same `delivery_id`.

**Pull transfers.** The receiver may be a browser that nobody can connect to, so the sender often cannot ask. The receiver closes the gap instead: it connects again and sends `fetch` with the `delivery_id`. The sender checks that this delivery belongs to the same `peer_id` and the same token or share, and offers it again. A receiver that already has everything answers `complete`. If the sender does not know the delivery, or its items have changed, it starts a new delivery with a new ID, which needs a use of its own (§3.4). A receiver that asked for one `delivery_id` and is offered another MUST NOT accept it without asking the person, because it may already have these files.

---

## 4. Layer 2 — iroh v1 Transport Binding (Normative)

The **iroh v1 binding** is the primary transport binding for PeerDrop (used by Waft and the reference Rust/WASM crate).

### 4.1 Transport Mapping

- **Peer identity (`peer_id`):** The `iroh::EndpointId` (32-byte Ed25519 public key) as 64 lowercase hex characters, in links, proofs and everywhere else but the mDNS label (§4.2).
- **ALPN:** `b"/peerdrop/1"`. A breaking change raises the number (`b"/peerdrop/2"`).
- **Streams:**
  - Initiator opens one QUIC bidirectional stream (`conn.open_bi()`) for the Layer 1 control stream.
  - File sender opens QUIC unidirectional streams (`conn.open_uni()`) for Layer 1 data streams on the **same QUIC connection** — regardless of whether the transfer started via `offer` (push) or `fetch` (pull).
- **No `iroh-blobs` required:** Implementations depend only on `iroh` (not `iroh-blobs`).

- **Flow control:** A receiver SHOULD offer at most 2 MiB of window for one stream. Current QUIC stacks (noq and quinn) end the whole connection once a stream holds more than 1,024 parts with holes between them, and a burst of packet loss in a larger window reaches that. The transfer then breaks on a connection that works. A binding that only sets the window of the whole connection MAY leave it as it is.

### 4.2 Privacy-Preserving LAN Discovery (mDNS)

Full peers operating in discoverable LAN mode advertise and browse using DNS-SD / mDNS (compatible with `iroh-mdns-address-lookup`, Apple Bonjour, Android `NsdManager`, and Linux Avahi):

- **Service type:** `_peerdrop._udp.local.`
- **Instance label:** The iroh `EndpointId`, in the spelling `iroh-mdns-address-lookup` uses: RFC 4648 base32, lowercase, no padding (52 characters). The `A`/`AAAA` and `SRV` records give its addresses and port. A peer that has a local address among them SHOULD be dialled only at those, so that it sees a local path at once (§3.5).
- **TXT records (minimal, privacy-preserving):**
  - `user-data=v=<version> rev=<token>` — one record, its two parts split by a space. `v` is the PeerDrop major version, `1`, or the newest one that the peer speaks. `rev` is an opaque token of at most 8 characters that changes whenever the device's display name or capabilities change, which lets browsers skip a `probe`. Readers MUST ignore parts they do not know.
  - `relay=<url>` (optional) — the relay the peer is reachable at
- **No PII in multicast:** Display names, user names, and photos MUST NOT be placed in cleartext mDNS TXT records. Peers fetch display metadata over an encrypted QUIC `probe` only when the target allows discovery.
- **Deduplication with app-specific protocols:** An app that also speaks its own protocol (such as Waft's `waft/control/1`) MAY advertise both services using the same `EndpointId`; peers that speak the app-specific protocol deduplicate by `EndpointId` and upgrade automatically.

### 4.3 Serverless URI & QR Format (`peerdrop://`)

PeerDrop defines a compact, serverless URI suitable for copy-paste and QR codes:

```text
peerdrop://v1/<endpoint_id>?m=<push|pull>&r=<relay_url>&a=<ip:port>#<token>
```

- `v1`: Binding version. A reader refuses a link with any other.
- `<endpoint_id>`: Target peer's iroh `EndpointId`.
- `m` (mode): `"push"` (default — caller connects and sends `offer`) or `"pull"` (caller connects and sends `fetch`).
- `r` (optional, repeatable): Percent-encoded iroh relay URL hint.
- Readers MUST ignore query parameters they do not know, and refuse a link whose binding version they do not speak.
- `a` (optional, repeatable): Direct `ip:port` socket address hint (IPv6 bracketed and percent-encoded).
- A link with neither `r` nor `a` is valid: the reader looks the peer up on the local network, or through the discovery its iroh endpoint has.
- `#<token>` (optional URI fragment): Capability token (`pdt_...`). Its grant MUST match `m`: a `push` token with `m=push`, a `pull` token with `m=pull`. The holder cannot see the grant; the issuer answers a wrong one with `"token_invalid"`. Placing the secret in the fragment prevents it from leaking in HTTP proxy logs or `Referer` headers if wrapped in web links.
- **App-level web wrappers:** Apps MAY wrap a `peerdrop://` payload inside their own HTTPS URL (for example `https://example.app/receive#<encoded>`) so people without an installed app land in a web client; web domains are never part of the PeerDrop specification itself.

### 4.4 First-Class Browser Operation (WASM)

Browsers cannot bind raw UDP sockets, run mDNS, or accept direct inbound QUIC connections. Under the iroh v1 binding, browsers are first-class peers in **both** directions via iroh's WASM relay transport (WebSocket / WebTransport):

- **Browser sending (push):** User scans or pastes a device's `peerdrop://v1/<id>?m=push#<token>` URI. Browser dials outbound over iroh WASM, exchanges `hello`, sends `offer` with its token proof, waits for `accept`, and streams each `File.stream()` chunk-by-chunk into a QUIC uni-stream, followed by the BLAKE3 trailer. Peak RAM stays constant regardless of file size.
- **Browser receiving (pull):** Sender creates an ephemeral `peerdrop://v1/<id>?m=pull#<token>` URI (or wraps it in a web URL). Browser dials outbound, exchanges `hello`, sends `fetch` with its token proof, receives `offer`, sends `accept`, and pipes incoming uni-streams directly into a browser download stream (Service Worker / File System Access API), checking the BLAKE3 trailer before it lets the download finish (§3.3).

### 4.5 Notes on Alternative Layer 2 Transport Bindings

Because Layer 1 does not depend on iroh types, other ecosystems can define sibling Layer 2 bindings (for example **Tailcat** over WireGuard/DERP, plain **TLS 1.3 + Yamux/TCP**, or **WebRTC DataChannels**) by specifying only:

1. How `peer_id` is formatted from the transport's authenticated key,
2. How the bidirectional control stream and unidirectional data streams map onto the transport's streams/channels, and
3. The transport's URI query parameters and discovery mechanism.

_(Peers must still share a Layer 2 transport — or connect through a dual-transport app/bridge — to exchange bytes directly.)_

---

## 5. Reserved for Later (informative)

This section is not part of version 1. Nothing implements it, and it leaves out what two implementers would need to agree on. It records the plan and keeps two capability names, `"pake-pair"` and `"short-code"`: a version 1 peer MUST NOT advertise them, and ignores them as it does any capability it does not know.

### 5.1 Interactive PAKE Pairing (`"pake-pair"`)

Allows two full peers to establish long-lived two-way trust (pinning each other's `peer_id`) over an untrusted network using a short shared secret (QR token or verbal code), without revealing profile information before proving the secret:

1. Initiator opens a control stream and sends `pair_start { hint, commit }` where `commit = BLAKE3(initiator_pake_msg)`.
2. Responder replies `pair_hello { pake }` (its SPAKE2 message).
3. Initiator sends `pair_reveal { pake, proof }` proving knowledge of the derived shared key `K` bound to both `peer_id`s.
4. Responder verifies `commit` and `proof`, then sends `pair_confirm { proof, profile }`.
5. Initiator verifies responder's `proof`, sends its `profile`, and both devices display a 6-digit SAS verification code derived from `K` (optional when started from a high-entropy QR secret) before sending `pair_done { accepted }`.

_(Follows the same commit-reveal SPAKE2 pattern documented in Waft's ADR 0005.)_

### 5.2 Serverless Short-Code Rendezvous (`"short-code"`)

Allows two peers across the internet to connect using a short human-readable code (e.g. `42-tiger-lantern`) with **zero custom mailbox server**:

1. The code splits into a public **slot prefix** (e.g. `42-tiger`) and the full **PAKE password** (`42-tiger-lantern`).
2. The listening peer derives a deterministic temporary Ed25519 keypair from `BLAKE3("peerdrop/rendezvous/v1\0" || slot_prefix)`, binds an ephemeral iroh rendezvous endpoint (or publishes its record via pkarr / Mainline DHT), and answers a single control message `locate` with its real `EndpointAddr` (encrypted under or followed immediately by a SPAKE2 proof over the full code before any profile or offer is exchanged).
3. The joining peer derives the same rendezvous `EndpointId` from `slot_prefix`, connects, resolves the peer, and runs the transfer or pairing handshake authenticated by the full code.

---

## 6. Conformance Test Vectors

The [fixtures](fixtures) and [scenarios](conformance.md) cover:

1. **Control framing:** Exact byte encodings of `probe`, `profile`, `hello`, `offer` (file + dir + inline text), `accept` (selective + resume offset), `decline`, `fetch`, `cancel`, `complete`, `delivery_check` and `delivery_status`, plus ignored unknown fields and the fallbacks for an unknown `status` and `reason`.
2. **Data streams and resume:** Exact `"PDD1"` headers and trailers for fresh, resumed and unknown-length (`u64::MAX`) streams, with known BLAKE3 digests. A partial file larger than 128 KiB with one damaged byte in the middle restarts from `0`. A wrong trailer never produces a saved file. A non-zero `flags` byte is rejected.
3. **Capability tokens:** Fixed `(token_secret, challenge, issuer_id, holder_id, operation)` vectors for `token_id` and `mac`. Rejected cases: a proof replayed on a new session, a second proof on one challenge, a proof sent without `hello`, an `offer` proof used for `fetch`, swapped peer IDs, a `push` token used for `fetch`, a path outside the target folder, and a revoked or expired token.
4. **URI parsing:** Valid and invalid `peerdrop://v1/...` URIs, fragment token extraction, and percent-encoded hints.
5. **Path sanitization & abuse guards:** Traversal (`../`), absolute paths, Windows drive prefixes, NUL bytes, case collisions, oversized control frames, and WAN unsolicited-offer refusal.
6. **End-to-end interop:** Reference `peerdrop` Rust crate + tiny `peerdrop` CLI transferring bidirectionally with `waft-core` (native and browser WASM).
7. **Negotiation:** Each row of the §2.2 table, with one peer that lacks the capability. An `offer` with no `hello` succeeds between two baseline peers.
8. **Deliveries:** `complete` is lost after the save, and `delivery_check` then returns `"saved"`. A repeat of a saved delivery gets `complete` and leaves one copy. A retry of only the failed items. A retry with a changed item gets `"delivery_conflict"`. A check from another `peer_id`, or after the record is dropped, gets `"unknown"`. Two attempts at once save one copy, also when neither was accepted before. A receiver that crashes between two items accepts the retry. A pull receiver that lost its connection after saving fetches again and reports `"saved"`.
9. **Results and cancel:** Each `status` and `reason`. An accepted file whose stream is reset before its header still gets a result. A cancel before `accept`, between two items, overtaken by its own stream reset, during the final rename, after the last save, and from each side. No answer within 15 seconds gives unconfirmed. No message holds a local path.
10. **Token uses:** With `max_uses` of 1: two deliveries race and one proceeds; the other gets `"busy"`, then `"token_used_up"` once the use is spent. A declined offer gives the use back, unless another attempt at that delivery is waiting. A repeat of a saved `push` delivery saves nothing, with and without `"delivery"`. A lost `offer` with inline text can be fetched again on the same use. An interrupted delivery continues after the issuer restarts. A `pull` holder that takes every byte and never sends `complete` cannot start a second delivery. Another `peer_id` or changed items cannot continue on the spent use.
11. **Storage:** One byte below, at and above the limit, for known and unknown sizes. Two transfers that fit only alone. Space that runs out during a write. A `body_len` that disagrees with the offer. Room is released after every kind of end.

---

## 7. Version 1 and Later

Version 1 was frozen on 2026-12-13, once the fixtures of §6 passed, Waft sent and received over this protocol, and a second implementation, in another language and written from this document alone, exchanged files with Waft.

- **What may change:** wording, when it was unclear, with a fixture for each rule it settles. New fields, capabilities, reasons and item kinds, which a version 1 peer ignores or answers as §2.3, §3.1 and §3.2 say.
- **What may not:** anything that makes two version 1 peers fail together. That is version 2, with its own ALPN. A peer can speak both by accepting both ALPNs.
- **Programs built on the draft:** the draft used `/peerdrop/0`, `"protocol": 0`, `v=0` in the mDNS record and `peerdrop://v0/` links. No release of Waft spoke it. Version 1 peers do not: the connection is refused when it opens, and a draft link is refused as one of another version. Nothing is sent in either case. Update the program and make new links. The messages are the same but for that number, the `accept` of nothing that now closes the connection, and the rule that every sender accepts `progress`.
