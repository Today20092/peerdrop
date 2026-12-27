# Straight from the browser: the binding `rtc`

- **Status:** Draft, an experiment. Off unless a program turns it on. Not part of PeerDrop v2.0.
- **Issue:** [#166](https://github.com/Today20092/peerdrop/issues/166). The [study](standalone-browser-study.md) has the reasons.
- **Built in:** a peer in plain JavaScript ([`interop/rtc`](../../../interop/rtc)) and the Python peer. Nobody outside the project has reviewed it.

A browser cannot open a QUIC or TCP connection to an address that it was given. The [web page](../../../interop/web/README.md) of PeerDrop therefore sends everything through a relay. This binding uses a WebRTC data channel instead: the bytes go straight from one device to the other, with no relay and no iroh on either side.

It replaces only what [§2.1](../peerdrop-v2.md#21-what-a-transport-must-give) asks of a transport. Everything above it, from `hello` to receipts, stays byte for byte the same. It is not [`x-webrtc`](x-webrtc.md), which starts with a working iroh session and moves only file bytes. An iroh endpoint stays the [common binding](../conformance/profiles.md) that every full peer needs.

MUST, MUST NOT and SHOULD have the meaning of RFC 2119.

## 1. Two codes

WebRTC needs both devices to know things about each other before the first packet. Each writes them into a **code**, a line of text. The initiator makes an `offer`, and the acceptor makes an `answer` to it. How the codes travel is up to the app: a local page, a chat, a server. Whoever carries them can stop the connection and can read the addresses in them. It cannot join the connection or change it (section 2).

```text
code    = "pdrtc1." || base64url(payload) || "." || base64url(signature)     without "="
payload = one JSON object
```

| Field | Rule |
| --- | --- |
| `v` | `1` |
| `kind` | `"offer"` or `"answer"` |
| `from`, `to` | The `peer_id` of the maker, and of the peer it is for |
| `ufrag`, `pwd` | Of ICE: 4 to 256 and 22 to 256 characters of `A-Z a-z 0-9 + /` |
| `fingerprint` | SHA-256 of the DTLS certificate that the maker will show, as 64 lowercase hex characters |
| `candidates` | 1 to 16 objects with `ip`, `port` (1 to 65535), `priority` (1 to 2^32 - 1) and `type` |
| `offer` | In an answer: SHA-256 of the payload bytes of the offer, as 64 lowercase hex characters |

`ip` is an IPv4 or IPv6 address without a zone, or the name that a browser gives its own address: 36 characters of `0-9 a-f -`, then `.local`. `type` is `"host"` or `"srflx"`. All candidates are UDP.

A code is at most 8,192 characters. Unknown fields are ignored. A reader MUST check every field **before** it gives anything to its WebRTC library, and MUST build the session description (SDP) for that library itself, from the checked fields. No text of the other peer goes into it as it came.

## 2. Who is on the other side

Browsers cannot use an Ed25519 key for DTLS, so the certificate cannot be the identity as in [`lan-quic`](lan-bindings.md). The identity key signs the certificate's fingerprint instead.

```text
signature = Ed25519(key of `from`, "peerdrop/rtc/v1\0" || payload)
```

1. A peer makes a new certificate and new ICE values for every code.
2. A reader MUST verify the signature with `from` as the key, and MUST refuse a code whose `to` is not itself or whose `kind` is not the one it waits for.
3. The initiator MUST know the acceptor's `peer_id` before it makes an offer, such as from a link. It MUST refuse an answer whose `from` is another peer or whose `offer` is not the hash of its own offer. An offer takes one answer.
4. The WebRTC library MUST compare the certificate of the DTLS handshake with `fingerprint`. Both sides show one.

Then each side knows that the holder of the other key made this certificate for this connection. Somebody who copies a code does not hold the certificate's key, so the handshake fails. The acceptor learns `from` as it would over iroh, and a connection grants nothing by itself.

**The page is a part of this.** A browser runs what the page's server sends. A page from somebody who wants to be in between can lie about all of the above. So take the page from the other device itself or from a place that you trust, and compare the [fingerprints](../peerdrop-v2.md#81-fingerprints) if it matters.

## 3. The connection

- **No servers.** A peer sets no STUN and no TURN server, and refuses `relay` candidates. So two devices find each other on one network, or where one has an address that the other can reach. A server for NAT traversal is a later step that needs its own consent.
- **The local network first.** A receiver lets [strangers offer only there](../peerdrop-v2.md#91-who-may-offer), and ICE takes the pair with the highest priority. So a program SHOULD give an address of a VPN a lower `priority` than those of the local network.
- **One data channel** with the label `peerdrop`, made on both sides (`negotiated`) with id 0, ordered and reliable. A second channel, or a message of text, ends the connection with code 1.
- **Streams** are those of [`lan-tcp`, sections 3 and 4](lan-bindings.md#3-streams), with the initiator as the dialler. The messages of the channel, one after the other, are the bytes of that layer. A message holds at most 16,391 bytes, one full frame. This also gives what a browser does not have: a way to hold back a sender that is too fast for the disk.
- **The end.** After `CLOSE`, a peer closes the data channel, waits up to 2 seconds for the other side to close it too, and then closes the connection. Closing the connection at once would lose the last frames.
- **Time.** A peer gives up 60 seconds after both codes are there, or after it made an answer that nobody uses.
- There is no ALPN. The start of a code, `pdrtc1.`, stands for `/peerdrop/2`.

## 4. Route policies

| Policy of this peer | In a browser | In a program |
| --- | --- | --- |
| `auto` | Yes | Yes |
| `direct_only`, `private_only` | No: the other peer could reach it through its own TURN server, and the browser would not see it | The same |
| `local_only` | No: a page cannot tell which networks its device is on | Not built |

With a peer that says `local_only`, a browser stops before any offer, as [§5.2](../peerdrop-v2.md#52-two-peers) wants for a path that is not known to be allowed.

## 5. What the JavaScript peer does

It has no WebAssembly, no build step and no dependency. It sends and receives as the [smallest peer](../peerdrop-v2.md#11-the-smallest-peer), with no capabilities:

- What arrives goes to the browser's downloads, so it only ever says `received`. An offer over 512 MiB gets `too_large`, as the page holds the files until they are complete.
- An empty folder is `skipped`, and a file's folders are not kept. Nothing goes on after a cut.
- Its key stays in the browser's storage, where not even the page can read it out.
- It needs `https://` or `http://localhost`, like all cryptography in a browser. It is tried with Chromium 161 and Firefox 162. Safari is not tried.

## 6. Try it

On one computer, from `interop/python`:

```sh
uv run python rtc.py receive --into inbox     # then open the address that it prints
uv run python rtc.py send photo.jpg           # the other direction
```

The program serves the page to this computer only, carries the two codes, and takes requests from no other website. For another device's browser, put a proxy with a certificate in front of it and name its address: `--origin https://name`.

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_rtc.py
```

**Tried on 2026-12-27**, everything on one Windows 11 PC. The Python peer passes all 321 version 2 scenarios of the [kit](../conformance.md) over this binding, with iroh's endpoint forbidden. The JavaScript peer agrees with the fixtures for messages, paths, streams and fingerprints, and exchanges files in both directions:

| From | To | Speed |
| --- | --- | --- |
| Chromium | Chromium | 10 MB/s, three runs of 200 MiB. A bare data channel between the same two pages carries 8.5 to 9.7 MB/s |
| Chromium | Python | 6.7 MB/s, one run of 64 MiB |
| Firefox | Python | 5.9 MB/s, one run of 64 MiB |
| Python | Chromium, Firefox | 6.4 MB/s, one run of 64 MiB each, with the time to connect |

These numbers say nothing about a real network, and they are no comparison with the [relayed page](../../benchmarks/browser-direct.md). On this PC the browser's own data channel is the limit, not the layer above it.

## 7. For a reviewer

- Is a signature over the fingerprint, both peer ids and the hash of the offer enough to tie DTLS to the two keys? The same key also signs TLS handshakes for iroh, with another start of the signed bytes.
- A code shows the addresses of its device to whoever carries it. A browser hides its own behind a `.local` name, but a program does not.
- An offer names the addresses that the other device then sends its first packets to, up to 16. So whoever brings an offer can point those packets at another machine, as with WebRTC anywhere. The packets carry no data that the sender of the offer chose, apart from the ICE name.
- Both WebRTC stacks put a message together before this layer sees its length. Chromium stops at 256 KiB. The Python library has no limit of its own that we know of.
- What still has to happen: Safari, two real devices, a network with NAT, measurements next to the relayed page, and this review.
