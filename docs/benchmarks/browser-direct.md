# Direct connections from a browser (#18)

**Decision: defer.** The web page stays relay-only. Nobody builds a WebRTC path until [#34](https://github.com/Today20092/peerdrop/issues/34) has LAN, WAN and NAT hardware to measure it on, and until the page itself is fast enough that the relay is what holds it back. On this PC it is not: the page takes about 5 MB/s, and the same relay carries about 23 MB/s between two native peers.

Everything below was measured on one PC, over loopback. No network was measured.

## What exists today

- **iroh 1.6.0** (`Cargo.lock`) gives a browser no direct path. Its documentation says: "All connections from browsers to somewhere else need to flow via a relay server", because browsers cannot send UDP to an IP address. It names WebTransport with `serverCertificateHashes`, and WebRTC, as ways to get direct connections that iroh "may" use later ([iroh: WebAssembly and Browsers](https://docs.iroh.computer/languages/wasm-browser)). In the browser build, iroh refuses an IP address with "IP is unsupported in browser".
- **iroh's custom transports** are Tor, Nym and Bluetooth, behind the feature `unstable-custom-transports`, which "is unstable and subject to change" ([iroh: Bluetooth transport](https://docs.iroh.computer/transports/bluetooth)). There is no WebRTC transport.
- **The browser** has what WebRTC needs: `RTCPeerConnection`, data channels, and its own certificates, whose fingerprints go in the session description ([MDN: `generateCertificate()`](https://developer.mozilla.org/en-US/docs/Web/API/RTCPeerConnection/generateCertificate_static), widely available since January 2020). A data channel is SCTP over DTLS ([RFC 8831](https://www.rfc-editor.org/rfc/rfc8831)). The fingerprints are only as trustworthy as the channel that carries them ([RFC 8827](https://www.rfc-editor.org/rfc/rfc8827)). An authenticated `/peerdrop/2` session would be such a channel.
- **The native side has no WebRTC.** `Cargo.lock` holds no WebRTC stack (no `webrtc`, no `str0m`).

## Why no prototype

A prototype that proves anything needs all of the following. That is not a bounded experiment:

1. a native WebRTC stack, which is a new and large dependency;
2. an `x-` capability with messages that carry the offer, the answer and the ICE candidates. Like any rule, it lives in four places: the specification, the schema, the fixtures, and both implementations ([AGENTS.md](../../AGENTS.md));
3. a binding of each DTLS fingerprint to the peer's iroh key, inside the authenticated session, so that the data channel is as authenticated as the QUIC connection;
4. `PDD2` frames over a data channel, with its own flow control, beside the QUIC streams.

**Route policy.** §5.1 lets `direct_only` use a relay for signaling but never for payload, so WebRTC signaled over a relay would fit `direct_only` on paper. The implementation is stricter today. §5.1 says that with current iroh the only way to enforce `direct_only` is an endpoint without a relay transport, so a native `direct_only` peer cannot even reach the page to signal. A page always uses a relay, so it refuses `direct_only` and `local_only` ([§5.1](../protocol/peerdrop-v2.md#51-the-four-policies)). A `direct_only` peer calls no relay, not even one that a link names (`a_peer_without_relays_calls_none_that_a_link_names` in [`routes.rs`](../../crates/peerdrop/tests/routes.rs)). Nothing in this experiment changes those rules. A WebRTC path would have to keep them: it must fail or pause under `direct_only` when no direct path exists, and never fall back to a relay.

## What the relay path costs today

[`bench_relay.py`](../../interop/python/browser/bench_relay.py) runs the page in Playwright's Chromium, a relay on 127.0.0.1 (`web relay`), and a native peer of the library (`web send`, a release build) that sends to the page. The person's click in the page is scripted. Its control, `web relay-speed`, sends the same bytes on one QUIC stream between two native endpoints that have only that relay and no IP transport, with no peerdrop and no browser.

```sh
export CC_wasm32_unknown_unknown=clang AR_wasm32_unknown_unknown=llvm-ar
cargo build -p peerdrop-web --target wasm32-unknown-unknown --release
cargo build -p peerdrop-web --example web --release
target/release/examples/web bundle target/wasm32-unknown-unknown/release/peerdrop_web.wasm target/web
cd interop/python
uv run --frozen python -m browser.bench_relay ../../target/web ../../target/release/examples/web --mib 64 --runs 3   # --downloads
```

The PC: an AMD Ryzen 9 3950X with 40 GB of memory, and Windows 11. The build helper of this PC held the runs to 16 of 32 threads, at below-normal priority. Playwright 1.65.2 with its Chromium. 64 MiB of random bytes, three runs each.

| | Result |
| --- | --- |
| Bundle | `peerdrop_web_bg.wasm` 8 274 503 bytes, 2 429 014 with gzip -9. The whole page is 8 375 252 bytes, 2 454 632 with gzip |
| Browser start to ready | 0.62 s, the first time (a new profile) |
| Reload to ready | 0.34, 0.34, 0.38 s |
| Native endpoint online at the relay | 0.25, 0.26, 0.27 s |
| Connection to the page, through the relay | 15, 16, 33 ms |
| `hello` both ways | 3, 3, 23 ms |
| **Page receives, OPFS** | **4.8, 4.9, 5.2 MB/s** |
| Page receives, browser downloads (`--downloads`) | 6.3, 6.3, 6.7 MB/s |
| **Control: native to native, same relay** | **22.0 to 23.4 MB/s** |
| For scale: native to native, direct, loopback | about 120 MB/s ([`perf/control-1.json`](perf/control-1.json), 32 MiB) |

The receive speed is the file size divided by the time from the click until the sender held the receipt. It includes the offer's answer and the final checks, so it is a floor.

**What this shows, on loopback only:**

- The page is the bottleneck, not the relay: it receives at about a fifth of what the relay carries. Without its own storage it is about 30 % faster, so OPFS costs some of it. The rest is in the page: QUIC, BLAKE3 and the relay's WebSocket, all in wasm or JavaScript. Nobody has profiled which part takes most.
- A direct path would not make this faster: it removes the relay, and the relay is not what is slow. Over a real network the relay can matter much more, through distance, a shared server and its bandwidth. Only #34 can measure that.
- Setting up a session through the relay is cheap on loopback: tens of milliseconds after the endpoint is online. WebRTC would add ICE and DTLS on top of that, after the session exists.
- The bundle is 2.4 MB with gzip. WebRTC itself is in the browser, so its own bundle cost would be small. The protocol code for it would add to the bundle, by an amount that nobody has measured.

## What is missing for a comparison

- **Hardware (#34):** two machines on a LAN, a WAN path, and NATs of known types, to measure how often a WebRTC path connects at all, and how fast relay and direct transfers are there. NAT success rate cannot be measured on one PC.
- **A WebRTC prototype**, with the four parts above, built only once #34 shows a reason for it.
- **The page's own ceiling:** a profile of where the 5 MB/s goes. A direct path pays off only once the page is faster than its relay.
- **Memory:** not measured.
- **Firefox, WebKit, Safari and phones:** only Chromium was measured.

## Ship or defer

**Defer.** What would be gained depends on numbers that only #34 can give. It costs a new native dependency, a new capability in four places, a second transport to secure and maintain, and compatibility with every peer that does not have it (they would keep the relay). The measurable part, on loopback, shows no gain: the page is slower than its relay. Look at this again when #34 shows that the relay limits browser transfers on real networks, and after the page's own speed has been profiled.
