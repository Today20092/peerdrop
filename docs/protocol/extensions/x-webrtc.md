# `x-webrtc`: Direct WebRTC DataChannel Upgrade for PeerDrop v2

- **Status:** Draft Extension RFC (experimental, off by default, not part of PeerDrop v2.0).
- **Capability name:** `x-webrtc`.
- **Related documents:** [`peerdrop-v2.md`](../peerdrop-v2.md) (§2, §4.3, §4.4, §5, §7), [`docs/extensions.md`](../../extensions.md), [`docs/benchmarks/browser-direct.md`](../../benchmarks/browser-direct.md).

MUST, MUST NOT, SHOULD and MAY have the meaning of RFC 2119.

---

## 1. Motivation

Browsers cannot open raw UDP sockets, so browser peers using iroh today send and receive all QUIC traffic over a relay WebSocket ([`browser-direct.md`](../../benchmarks/browser-direct.md)). On LAN and WAN networks where the two peers can reach each other directly, routing file bytes through a relay adds latency, competes for shared relay bandwidth, and prevents browser peers from participating in `direct_only` or `local_only` transfers.

WebRTC DataChannels (SCTP over DTLS over ICE/UDP, RFC 8831) are available in every modern browser and in native stacks (such as `str0m` or `webrtc-rs`), and support direct peer-to-peer UDP hole punching and LAN delivery. Normally WebRTC requires an external trusted signaling server to authenticate DTLS certificate fingerprints (RFC 8827). PeerDrop already has an end-to-end authenticated `/peerdrop/2` QUIC session between two Ed25519 `peer_id`s, which can serve as the signaling channel and cryptographically bind each peer's ephemeral DTLS certificate to its Ed25519 identity.

This RFC specifies `x-webrtc` completely enough for an independent browser and native implementation to interoperate.

---

## 2. Design Principles

1. **Control stays on `/peerdrop/2`.** All JSON control messages (`offer`, `accept`, `decline`, `progress`, `pause`, `cancel`, `complete`, `range_request`, `delivery_check`, `delivery_status`, tokens and receipts) remain on the `/peerdrop/2` QUIC control stream(s). WebRTC carries **data streams (`PDD2`) only**. This avoids split-brain control state and preserves all v2.0 token, delivery, and receipt guarantees unchanged.
2. **Off by default, strictly negotiated.** A peer lists `x-webrtc` in `hello.capabilities` only when its user explicitly enables it. Neither peer sends any `x-webrtc_*` message unless both `hello` messages list `x-webrtc`.
3. **Cryptographically bound to both Ed25519 `peer_id`s.** Both DTLS fingerprints are exchanged over the authenticated `/peerdrop/2` session AND signed by each peer's Ed25519 identity key over a domain-separated session transcript.
4. **Structured signaling, no untrusted SDP parsing.** Peers exchange minimal JSON fields (`ice_ufrag`, `ice_pwd`, `dtls_fingerprint`, `dtls_sig`, structured ICE candidates) rather than raw SDP strings, eliminating SDP parser attack surface and browser dialect mismatches.
5. **Fail-closed route policies.** `direct_only`, `local_only`, and `private_only` (§5) are enforced strictly before ICE candidate gathering, during candidate filtering, and continuously during transfer.

---

## 3. Route Policy Enforcement (Fail-Closed)

Both peers compute the session's effective route permissions from the two `hello.route_policy` values exactly as defined in §5.2. `x-webrtc` MUST NOT weaken any column of §5.1 or §5.2:

| Effective payload policy | Signaling path | Allowed ICE candidate types | STUN / TURN servers | Fallback to QUIC relay if WebRTC fails? |
| --- | --- | --- | --- | --- |
| `auto` + `auto` | Direct or relay (`/peerdrop/2`) | `host`, `srflx`, `prflx` (no `relay`) | Public or private STUN; **no third-party TURN** | **Yes** (QUIC direct or relay) |
| Any pair allowing direct only (`direct_only` without `local_only`) | Direct or signaling relay (only if the peer's transport allows signaling relay per §5.1) | `host`, `srflx`, `prflx` (**MUST reject `relay`**) | Public or private STUN (if `public_lookup` permits); **zero TURN servers** | **NO.** Fail closed: pause (`"route_policy"`) or close (§5.2 step 3) |
| Any pair with `local_only` | Local direct only (§5.1, §9.1) | **`host` on local networks ONLY** | **Zero STUN, zero TURN** | **NO.** Fail closed (§5.2 step 3) |
| `private_only` + `private_only` (or `auto` + `private_only`) | Direct or owner's private relay | `host`, plus `srflx`/`prflx` from owner's private STUN only | Owner-configured private STUN only; **zero public STUN/TURN** | **Yes, to direct or owner's private relay only** |

**Mandatory candidate filtering rules:**

1. **No public TURN.** PeerDrop already has its own relays for `auto` and `private_only`. Implementations MUST NOT configure third-party public TURN servers and MUST drop any incoming `typ relay` candidate when effective `payload_relay` is empty (or unconditionally in this version of `x-webrtc`, since relayed bytes already have a QUIC path).
2. **`local_only` host filter.** Under any pair containing `local_only`, a peer MUST:
   - configure zero ICE servers (`iceServers: []`);
   - emit and accept ONLY `type: "host"` candidates whose `ip` is a local network address per §9.1 (loopback, link-local, RFC 1918, or IPv6 ULA on an attached local interface, excluding `100.64.0.0/10`, `fd7a:115c:a1e0::/48`, and tunnel interfaces);
   - drop mDNS `.local` host candidates that resolve outside the local network (or resolve and verify before adding);
   - poll the selected ICE candidate pair (recommended: every 100 ms, matching §5.2 step 3) and immediately close the WebRTC PeerConnection and stop file bytes if the selected remote address leaves the local network.
3. **`direct_only` zero-leak guarantee.** Under any pair where `payload_relay` is empty, the file sender MUST NOT open any QUIC data stream on a relayed path while waiting for WebRTC. If WebRTC fails to reach `x-webrtc_ready` within the upgrade deadline (recommended: 10 s), the transfer fails closed with `"route_policy"` (never falling back to an iroh relay). If WebRTC disconnects mid-transfer, the sender stops file bytes immediately and sends `pause` with `"route_policy"` (if `pause` is negotiated and control may stay) or closes with code `0` (§5.2 step 3).

---

## 4. Cryptographic Identity Binding

Each peer generates an ephemeral DTLS key pair and self-signed certificate for the `RTCPeerConnection` (ECDSA P-256 MUST be supported; browsers use `RTCPeerConnection.generateCertificate({ name: "ECDSA", namedCurve: "P-256" })`).

Let:
- `initiator_peer_id`: 64-char lowercase hex Ed25519 `peer_id` of the `/peerdrop/2` session initiator (§2.2).
- `acceptor_peer_id`: 64-char lowercase hex Ed25519 `peer_id` of the `/peerdrop/2` session acceptor (§2.2).
- `session_nonce`: 32 fresh random bytes chosen by the offerer, encoded as 64 lowercase hex characters.
- `dtls_fingerprint`: SHA-256 digest of the peer's DER-encoded DTLS certificate, encoded as 64 lowercase hex characters (no colons).
- `role`: `"offerer"` for the session initiator, `"answerer"` for the session acceptor.
- `lp(x)`: 2-byte big-endian unsigned byte length of `x` followed by `x` (§8.3).

Each peer signs its DTLS binding with its long-term Ed25519 identity secret key (RFC 8032):

```text
binding_input =
  "peerdrop/webrtc-dtls/v1\0"
  || lp(initiator_peer_id)         (64 ASCII bytes)
  || lp(acceptor_peer_id)          (64 ASCII bytes)
  || lp(role)                      ("offerer" or "answerer")
  || lp(session_nonce_raw)         (32 raw bytes)
  || lp(dtls_fingerprint_raw)      (32 raw bytes)

dtls_sig = Ed25519_Sign(own_secret_key, binding_input)   (64 bytes -> 128 lowercase hex chars)
```

**Mandatory verification before sending or accepting any `PDD2` byte:**

1. Verify `Ed25519_Verify(remote_peer_id, binding_input, dtls_sig)` using the remote `peer_id` proved by the `/peerdrop/2` transport and the peer's own view of `initiator_peer_id`, `acceptor_peer_id`, `role`, and `session_nonce`.
2. If signature verification fails, send `x-webrtc_close` with `"fingerprint_mismatch"`, close the WebRTC connection immediately, and close the `/peerdrop/2` connection with protocol error code `1`.
3. Pass the verified `dtls_fingerprint` into the local WebRTC stack as the expected remote DTLS certificate fingerprint so the DTLS stack itself rejects any handshake whose peer certificate does not match byte-for-byte.

---

## 5. Signaling Channel and Wire Messages

### 5.1 Stream Placement and Roles

To eliminate glare, roles are fixed by the `/peerdrop/2` session:
- **Session initiator** = WebRTC **offerer**, ICE **controlling**, DTLS `setup: "actpass"`.
- **Session acceptor** = WebRTC **answerer**, ICE **controlled**, DTLS `setup: "active"`.

**Stream placement:**
- **Persistent session (`multi_transfer` negotiated):** The session initiator opens a dedicated bidirectional control stream (counted against `max_concurrent_transfers`, §4.2) whose first message is `x-webrtc_offer`. All `x-webrtc_*` messages for this upgrade travel on that control stream. The stream stays open for trickle ICE and teardown, and closes cleanly once the session ends or WebRTC closes. Transfers run concurrently on their own control streams as usual.
- **Single session (`multi_transfer` not negotiated):** Right after both `hello` messages (and after any §11.2 code confirmation), the initiator MAY send `x-webrtc_offer` on control stream 0 before sending `offer` or `fetch`. The peers exchange `x-webrtc_answer`, `x-webrtc_ice`, and `x-webrtc_ready` (or `x-webrtc_close`) on control stream 0. Once `x-webrtc_ready` (both sides) or `x-webrtc_close` is exchanged, control stream 0 proceeds to `offer`/`fetch` as in §4.2. If the initiator sends `offer` or `fetch` immediately after `hello` without `x-webrtc_offer`, no WebRTC upgrade occurs.

All `x-webrtc_*` frames follow §3.1 and §3.2 and are bounded by effective `max_control_bytes` (minimum 4,096 bytes). Any `x-webrtc_*` message received when `x-webrtc` is not negotiated is malformed (connection close code `1`).

### 5.2 Message Definitions

#### `x-webrtc_offer` (offerer -> answerer)

```json
{
  "type": "x-webrtc_offer",
  "session_nonce": "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
  "dtls_fingerprint": "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90",
  "dtls_sig": "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
  "ice_ufrag": "u7f9k2m1",
  "ice_pwd": "p9q2r5s8t1v4w7x0y3z6a9b2",
  "dtls_setup": "actpass",
  "max_message_size": 65536
}
```

| Field | Required | Rule |
| --- | --- | --- |
| `session_nonce` | Yes | 64 lowercase hex chars (32 fresh random bytes) |
| `dtls_fingerprint` | Yes | 64 lowercase hex chars (SHA-256 of DTLS cert DER) |
| `dtls_sig` | Yes | 128 lowercase hex chars (Ed25519 signature of §4 binding) |
| `ice_ufrag` | Yes | 4 to 256 chars of `[A-Za-z0-9+/]` (RFC 8839) |
| `ice_pwd` | Yes | 22 to 256 chars of `[A-Za-z0-9+/]` (RFC 8839) |
| `dtls_setup` | Yes | MUST be `"actpass"` in `x-webrtc_offer` |
| `max_message_size` | Yes | Integer in `[16384, 65536]` (effective SCTP message cap = `min(offer, answer)`) |

#### `x-webrtc_answer` (answerer -> offerer)

Same fields as `x-webrtc_offer`, except:
- `session_nonce` MUST equal the offer's `session_nonce`.
- `dtls_setup` MUST be `"active"`.
- `dtls_sig` signs with `role = "answerer"`.

#### `x-webrtc_ice` (either side -> other side)

Sent after `x-webrtc_offer` (from offerer) or `x-webrtc_answer` (from answerer) for trickle ICE.

```json
{
  "type": "x-webrtc_ice",
  "session_nonce": "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
  "candidate": {
    "foundation": "1",
    "priority": 2122260223,
    "ip": "192.168.1.42",
    "port": 51234,
    "type": "host"
  }
}
```

End of local ICE gathering:

```json
{
  "type": "x-webrtc_ice",
  "session_nonce": "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
  "candidate": null
}
```

| Field | Required | Rule |
| --- | --- | --- |
| `session_nonce` | Yes | Must match the active upgrade's `session_nonce` |
| `candidate` | No (`null` = end-of-candidates) | Structured UDP ICE candidate object |
| `candidate.foundation` | Yes | 1 to 32 chars of `[A-Za-z0-9+/]` |
| `candidate.priority` | Yes | Integer in `[1, 4294967295]` |
| `candidate.ip` | Yes | Valid IPv4 or IPv6 literal (no brackets, no zone id), or `.local` mDNS hostname (`<= 64` chars, `[a-z0-9-]+\.local`) |
| `candidate.port` | Yes | Integer in `[1, 65535]` |
| `candidate.type` | Yes | `"host"`, `"srflx"`, or `"prflx"` (`"relay"` is malformed/refused) |
| `candidate.raddr`, `candidate.rport` | Optional (with `srflx`/`prflx`) | Related address/port if disclosed (optional; `0.0.0.0` / `::` allowed for privacy) |

**Candidate bounds:** each peer MUST send at most **64** `x-webrtc_ice` messages per upgrade. Receiving a 65th candidate message is ignored or closes the upgrade with `"done"`; any malformed candidate object is a protocol error on the signaling stream.

#### `x-webrtc_ready` (either side -> other side)

```json
{
  "type": "x-webrtc_ready",
  "session_nonce": "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
}
```

Sent once ICE has selected a policy-compliant pair, DTLS has verified the remote certificate fingerprint, and the SCTP association is open. Data streams MAY be opened over WebRTC once both peers have exchanged `x-webrtc_ready` (or as soon as the file sender's local SCTP association is open and it has received the peer's `x-webrtc_ready`).

#### `x-webrtc_close` (either side -> other side)

```json
{
  "type": "x-webrtc_close",
  "session_nonce": "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
  "reason": "ice_failed"
}
```

`reason` is `"done"`, `"timeout"`, `"ice_failed"`, `"route_policy"`, `"fingerprint_mismatch"`, or `"fallback"` (unknown codes read as `"fallback"`).

### 5.3 Minimal Local SDP Synthesis (for Browser APIs)

Because browser `RTCPeerConnection` consumes SDP, a browser synthesizes the remote SDP locally from the validated JSON fields (never interpolating unchecked strings):

```text
v=0
o=- 0 2 IN IP4 127.0.0.1
s=-
t=0 0
a=group:BUNDLE 0
a=msid-semantic: WMS
m=application 9 UDP/DTLS/SCTP webrtc-datachannel
c=IN IP4 0.0.0.0
a=ice-ufrag:<ice_ufrag>
a=ice-pwd:<ice_pwd>
a=ice-options:trickle
a=fingerprint:sha-256 <AA:BB:...:FF>
a=setup:<dtls_setup>
a=mid:0
a=sctp-port:5000
a=max-message-size:<max_message_size>
```

Each validated `x-webrtc_ice` candidate is formatted locally as:

```text
candidate:<foundation> 1 udp <priority> <ip> <port> typ <type>
```

---

## 6. Carrying `PDD2` Streams and SCTP Backpressure

### 6.1 DataChannel Mapping

- Each PeerDrop data stream (mode `0`, mode `1`, or mode `2` if `x-small-batch` is negotiated) maps 1:1 to a single WebRTC DataChannel opened by the **file sender**.
- Channel parameters MUST be:
  - `ordered: true`
  - reliable (neither `maxRetransmits` nor `maxPacketLifeTime` set)
  - `protocol: "peerdrop-pdd2"`
  - `label`: `"pdd2/<seq>"` (ASCII, unique per peer connection, e.g. `pdd2/0`, `pdd2/1`)
  - `binaryType = "arraybuffer"` (in browsers)
- Concurrency: the file sender MUST have at most effective `max_concurrent_streams` open DataChannels per transfer (counted together with any QUIC data streams of that transfer).
- **Stream payload:** concatenating all binary SCTP messages received on the DataChannel yields the exact byte sequence of a PeerDrop v2 data stream (`PDD2` header + body + trailer/sentinel), identical to a QUIC unidirectional stream (§7.1–§7.5, §11.6, §11.9).
- **End of stream (FIN):** the sender calls `channel.close()` after writing the final byte. The receiver treats DataChannel `close` as stream EOF (FIN).
- **Stopping a stream:** to stop an unwanted or failed stream (§7.1, §7.6), the receiver closes the DataChannel immediately; the sender observes `close` and stops sending further bytes for that stream.
- **Bad header / framing protocol error:** a `PDD2` header error or mode 2 framing error closes the WebRTC PeerConnection AND closes the `/peerdrop/2` QUIC connection with code `1`.

### 6.2 SCTP Message Chunking and Backpressure

- **Chunk size:** the sender MUST slice stream writes into SCTP binary messages of at most `effective_max_message_size = min(offer.max_message_size, answer.max_message_size)` bytes (16,384 to 65,536 bytes; 16 KiB is always safe across Chromium, Firefox, WebKit, and native SCTP stacks). A receiver MUST reject any single SCTP message larger than `effective_max_message_size` and any text (non-binary) DataChannel message as a protocol error (code `1`).
- **Sender backpressure:** WebRTC `RTCDataChannel.send()` is non-blocking and throws or terminates the channel if its internal send buffer overflows (~16 MiB in Chromium). Therefore the sender MUST:
  - set `bufferedAmountLowThreshold = 262_144` (256 KiB);
  - pause reading from disk and await the `bufferedamountlow` event whenever a channel's `bufferedAmount >= 1_048_576` (1 MiB) OR aggregate `bufferedAmount` across all open channels >= `4_194_304` (4 MiB).
- **Receiver backpressure:** a receiver whose disk or OPFS sink falls behind bounds its in-memory queue per channel (recommended: 2 MiB) and applies SCTP flow-control backpressure (in native stacks, by withholding SCTP `a_rwnd` updates; in browsers, by bounding `max_concurrent_streams` and chunk sizing).

---

## 7. Upgrade Deadlines and Fallback

| Event | Recommended timeout | Behavior |
| --- | --- | --- |
| `x-webrtc_offer` -> `x-webrtc_answer` | 5 s | Abort upgrade (`x-webrtc_close: "timeout"`). Under `auto`/`private_only`, use QUIC. Under `direct_only`/`local_only`, fail closed (`"route_policy"`). |
| ICE + DTLS + SCTP to `x-webrtc_ready` | 5 s (LAN) / 10 s (WAN) | Same as above (`x-webrtc_close: "ice_failed"`). |
| WebRTC disconnects mid-transfer | Immediate (`iceconnectionstatechange` -> `failed`/`disconnected` > 3 s) | In-flight DataChannels end as truncated (`"not_received"`). Under `direct_only`/`local_only`, pause (`"route_policy"`) or close (§5.2 step 3). Under `auto`/`private_only`, remaining or retried items MAY proceed over QUIC. |

In a persistent session (`multi_transfer`), transfers MAY start immediately over QUIC while WebRTC upgrades in the background (when policy allows QUIC payload), switching new data streams onto WebRTC once both sides have exchanged `x-webrtc_ready`. A single data stream MUST NOT split bytes across QUIC and WebRTC; each stream runs wholly on one transport.

---

## 8. Security Considerations and Threats

| Threat | Mitigation |
| --- | --- |
| MITM swaps DTLS certificate fingerprint during signaling | Fingerprints travel inside the mutually authenticated `/peerdrop/2` QUIC session AND are signed by each peer's Ed25519 `peer_id` over `session_nonce` and both `peer_id`s (§4). |
| Malicious SDP injection attacks browser SDP parser | Raw SDP is never sent on the wire; structured JSON fields with strict regex/range checks are validated before synthesizing minimal SDP (§5.3). |
| Policy bypass via TURN or public STUN under `local_only` / `direct_only` / `private_only` | Strict per-policy ICE server and candidate filtering (§3); zero public TURN; continuous selected-pair enforcement. |
| Candidate flooding / memory exhaustion | Hard cap of 64 `x-webrtc_ice` messages per peer, `max_control_bytes` frame limit, strict `max_message_size` <= 64 KiB, and `max_concurrent_streams` channel cap. |
| Browser IP address disclosure | `x-webrtc` is off by default; under `local_only` only local host addresses are gathered and never sent to any public server. |

---

## 9. Bad-Input Vectors Required Before Promotion

Per [`docs/extensions.md`](../../extensions.md), before `x-webrtc` can be promoted or enabled by default it requires:

1. **Outside cryptography/security review** of the DTLS-to-Ed25519 binding and browser SDP synthesis.
2. **Real-network measurements** on LAN, WAN, and symmetric/cone NAT topologies (#34) demonstrating net speedup over iroh relay after addressing the browser wasm bottlenecks noted in [`browser-direct.md`](../../benchmarks/browser-direct.md).
3. **Two independent implementations** (e.g., Rust + browser JS, and Python `aiortc`/native) interoperating bidirectionally.
4. **Bad-input test vectors (`webrtc-v2.json` and `x-webrtc.schema.json`)** covering:
   - `x-webrtc_offer` sent without negotiated `x-webrtc` -> protocol error (code `1`);
   - invalid `dtls_sig` or signature for swapped `peer_id`s / wrong `role` / wrong `session_nonce` -> `fingerprint_mismatch` + code `1`;
   - DTLS handshake presenting a certificate whose SHA-256 differs from the signed `dtls_fingerprint` -> rejected before any DataChannel byte;
   - `typ relay` candidate or public `srflx` candidate under `local_only` -> rejected fail-closed;
   - `direct_only` ICE failure -> zero bytes sent over QUIC relay;
   - `ice_ufrag` / `ice_pwd` containing CR/LF or SDP injection characters -> malformed (code `1`);
   - `max_message_size` outside `[16384, 65536]` -> malformed (code `1`);
   - non-binary or oversized SCTP DataChannel message -> protocol error (code `1`).
