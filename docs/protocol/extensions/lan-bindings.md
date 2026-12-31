# Local connections without iroh: `lan-tcp` and `lan-quic`

- **Status:** Draft, an experiment. Off unless a program turns it on. Not part of PeerDrop v2.0.
- **Issue:** [#165](https://github.com/Today20092/peerdrop/issues/165). The [study](direct-lan-study.md) has the reasons and the libraries.
- **Built in:** the Python peer has both. The Rust library has both too, behind the Cargo features `lan-quic` and `lan-tcp`. Nobody outside the project has reviewed it.

An iroh endpoint stays the [common binding](../conformance/profiles.md) that every full peer needs. This page describes two other ways to connect for devices on one local network where iroh does not fit. `lan-quic` is plain QUIC (RFC 9000), and `lan-tcp` is TLS 1.3 over TCP. Prefer `lan-quic`: it already has the streams that `lan-tcp` needs section 3 for, and a lost packet holds back only its own stream. They replace only what [§2.1](../peerdrop-v2.md#21-what-a-transport-must-give) asks of a transport. The messages are the same over all three transports. The optional address list in section 5 belongs to `x-pake-pair` and needs no separate capability.

MUST, MUST NOT and SHOULD have the meaning of RFC 2119.

## 1. Who is on the other side

These rules are the same for both bindings.

1. Both peers use TLS 1.3. An older version MUST be refused. There is no 0-RTT and no session resumption, so each connection proves both keys again.
2. Both peers show an X.509 certificate for their Ed25519 key: the key of their `peer_id`. A server MUST refuse a client that shows none, and either MUST refuse a key of another kind.
3. The certificate signs itself. Names, dates, extensions and the issuer MUST NOT decide anything. The `peer_id` is the 32 bytes of the public key, and the TLS handshake proves that the peer holds its private half. An implementation that replaces its library's certificate check MUST keep the check of that handshake signature.
4. The dialler MUST compare this `peer_id` with the one it wanted, before it sends any message. Another one ends the attempt. It SHOULD compare inside the handshake, when the acceptor shows its certificate: TLS then ends before the dialler shows its own, so another peer at that address does not learn who dialled.
5. ALPN is `/peerdrop/2`. A peer that does not select it is refused. There is no version 1 here.

The accepting peer learns the dialler's `peer_id` the same way, and treats it as it would over iroh. A connection grants nothing by itself.

A [delivery](../peerdrop-v2.md#94-deliveries-and-retries) belongs to a `peer_id` and not to a connection. So one that was cut goes on over another binding, if both peers show the same key there.

## 2. Local only

A peer MUST NOT dial an address, or answer a peer at an address, outside the local network of [§9.1](../peerdrop-v2.md#91-who-may-offer). It asks no lookup service and uses no relay. The address of a TCP connection never changes. Over `lan-quic` a peer MUST NOT follow the other one to a new address (RFC 9000 §9). So the route stays what it was when it began. For another address, make another connection.

A peer listens on a chosen address of a local network, or on all of them if it refuses the others as above.

## 3. Streams

**`lan-quic`** uses the streams, limits, resets and close codes of QUIC as [§2.2](../peerdrop-v2.md#22-the-iroh-binding) does with iroh, and sends no datagrams. A peer opens its streams in order. It SHOULD ask the system for a large receive buffer for its UDP socket: this implementation asks for 7 MiB, as iroh does. With the system's default a fast sender overruns it, and the lost packets make a transfer two to four times slower. The rest of this section is not for it.

**`lan-tcp`** has one channel for everything, and shares it like this.

After the handshake both sides send **frames** at once. A frame is a header of 7 bytes and a body. Numbers are big-endian.

| Bytes | Field |
| --- | --- |
| 1 | Kind |
| 4 | Stream number |
| 2 | Length of the body |

| Kind | Name | Body | What it says |
| --- | --- | --- | --- |
| 0 | `DATA` | 1 to 16,384 bytes | The next bytes of the stream |
| 1 | `FIN` | None | Its sender finished the stream |
| 2 | `RESET` | A code of 4 bytes | Its sender cut the stream off |
| 3 | `STOP` | A code of 4 bytes | The receiver wants no more of it |
| 4 | `CREDIT` | A count of 4 bytes | The other side may send this many bytes more on this stream, or on all together for stream `0xFFFFFFFF` |
| 5 | `STREAMS` | A count of 4 bytes | The other side may open this many streams, counted from the first. The stream number is 0 for control streams and 2 for data streams |
| 6 | `CLOSE` | A code of 4 bytes | The connection ends. The stream number is 0 |
| 7 | `PING` | None | Nothing: the sender is still there. The stream number is 0 |

**Numbers.** Streams have the ids that QUIC gives them. The dialler's control streams are 0, 4, 8 and so on, the acceptor's 1, 5, 9. The dialler's data streams are 2, 6, 10, the acceptor's 3, 7, 11. This keeps the stream numbers of §2.1, and so the proofs of [§8.3](../peerdrop-v2.md#83-proofs). A stream opens with the first frame that names it, and that opens those of its kind with a lower number too.

**Ends.** Each direction of a control stream ends by itself. `FIN` and `RESET` are the last frame of a direction. After a `RESET` the receiver drops what it did not read yet. A `STOP` is answered with a `RESET` with the same code, unless that direction is already over. Then `STOP` and `CREDIT` count for nothing. `DATA` that still arrives after a `STOP` is dropped, and it counts for the room below.

**Room.** At first each side may have 1,048,576 bytes on their way on each stream, and 16,777,216 on all together. Only bodies of `DATA` count. The receiver gives room back with `CREDIT` once the bytes left its buffer, also those it dropped. Each side may open 32 streams of each kind at first. `STREAMS` raises that and never lowers it. A receiver SHOULD give room back in large steps, such as half a window.

**Turns.** A sender takes one `DATA` frame from each stream that is ready and has room, in turn, and sends all other frames first. A stalled file then never holds back a cancel.

**Quiet.** A peer that sent nothing for 10 seconds sends a `PING`. A peer that heard nothing for 30 seconds gives up the connection.

**The end.** `CLOSE` is the last frame, with the code that §2 gives a connection. Then the sender ends TLS and TCP. A TCP connection that ends without it was lost. A peer that waits longer than 5 seconds to send its `CLOSE` drops the connection.

## 4. What to refuse

Each of these ends the connection with `CLOSE` and code 1:

- an unknown kind, or a body whose length does not fit its kind. The header is enough to refuse it, before the body arrives
- `CLOSE` or `PING` with a stream number other than 0, or `STREAMS` with one other than 0 or 2
- `DATA`, `FIN` or `RESET` on a direction that is over
- a stream beyond the last `STREAMS`, or one of the receiver's own that it did not open
- `DATA`, `FIN` or `RESET` from the side that only receives on a data stream, or `STOP` or `CREDIT` from the side that sends on it
- more bytes on a stream, or on all together, than there was room for
- a peer that causes answers and does not read them. Bound the answers that wait: this implementation keeps 1,024

A peer keeps a finished stream only as part of a count, so its memory does not grow with their number. It has a limit of its own on connections whose handshake is not over, and on how long that takes. The Python peer waits 20 seconds.

[`bindings-draft.json`](../fixtures/bindings-draft.json) holds a certificate, frames to accept with what they leave, all of the above to refuse, and the pairing messages and mDNS texts of section 5, from a [script](../fixtures/generate_bindings.py) that shares no code with an implementation.

## 5. Where a peer listens

A link names it with `x-lan-tcp=` or `x-lan-quic=`, once for each address, written like [`a=`](../peerdrop-v2.md#101-links). A reader without this binding passes over it. The address of such a listener MUST NOT go into `a=`, which means an iroh endpoint. A link that only has these hints is for peers with this binding. They do not go into the short link for a QR code.

Two peers that did not use such a link learn it in one of these ways. A peer uses them only while its person has `lan-tcp` on.

- **Pairing** ([§11.3](../peerdrop-v2.md#113-pairing-x-pake-pair)). Each side's `x-pair` has `x-lan-tcp`, a list of at most 16 addresses where it listens. The addresses are written like `a=`. A peer that listens nowhere at the moment sends an empty list. A peer that implements this binding reads any other value as malformed, also while its person has it off, and every other peer ignores the field. It is sent only after that side's person said yes. The other side stores the list with the paired peer, in place of an earlier one, also when it is empty, and dials it later by `peer_id`. It stays as it was at the pairing: a peer that has another address or port since then is not found this way until both pair again. A peer SHOULD therefore keep its port.
- **The local network** ([§10.2](../peerdrop-v2.md#102-the-local-network)). The `user-data` has `x-lan-tcp=<port>`, 1 to 65535 without a leading zero. The peer listens at that port on addresses of the same record, but not always on all of them: the Rust library listens on IPv4 alone. A reader tries each, as in the rules below. So a device that finds a [spoken code](../peerdrop-v2.md#112-meeting-by-code-x-short-code-and-x-pake-pair) by its slot can go on over TCP. A reader passes over a value that is no port. mDNS itself runs over UDP: where a network blocks that too, the other device needs a link.

The rules of sections 1 and 2 stay the same: an address from either place proves nothing, and one outside the local network is never dialled.

A dialler SHOULD NOT wait for one address to fail before it tries the next. It gives each a head start of about 250 milliseconds, and goes on at once when one fails. It MUST limit how many it tries at the same time: 8 is enough. The first connection that proves the wanted `peer_id` stays. The dialler ends the others before it sends any message there.

A peer that also has iroh SHOULD give the usual way a head start, and use `lan-tcp` when that fails or takes long. The Rust library waits 2 seconds, then tries both, and keeps the first connection that proves the wanted `peer_id`. So `lan-tcp` costs nothing where UDP works.

A peer that listens only with `lan-tcp` has no record on the local network yet, as that names a port for UDP.

## 6. Try it

**With the command.** Both devices turn it on, and the link, the spoken code or the pairing has to be made with the option on:

```sh
peerdrop serve --experimental-lan-tcp
peerdrop token create --into ./inbox --link-file inbox.secret
# take the file to the other device over a private channel
peerdrop send photo.jpg --to inbox.secret --experimental-lan-tcp
```

**With the Python peer.** Two devices on one network, from `interop/python`. Add `--binding lan-quic` before `receive` and `send` for QUIC:

```sh
uv run python lan.py receive --address 192.168.1.20 --link-file link --into inbox
# take the file `link` to the other device: whoever reads it can send
uv run python lan.py send --link-file link photo.jpg
```

If the sender waits 30 seconds and fails, a firewall on the receiving device often drops the connection. Allow the port that you give with `--port`.

**Tried on 2026-12-27.** Windows 11 sent 200 MB and a folder of five files to Ubuntu under WSL 2 on the same PC, over their virtual network, in 2.7 seconds. The hashes on both sides are the same. The other way, Windows did not answer the connection, and its firewall settings stayed as they were.

**Two devices, the same day.** A Windows 11 PC on Wi-Fi and a Linux PC on a cable, on one home network. Each run sent one generated file of 200 MB and five small ones, and every hash was right. The Windows PC always dialled. The table has the median, and the fastest and slowest run, in seconds:

| Peer | Binding | Runs each way | To Linux | To Windows |
| --- | --- | --- | --- | --- |
| Rust | iroh | 4 | 3.1 (2.7 to 3.9) | 2.9 (2.5 to 3.2) |
| Rust | `lan-quic` | 4 | 3.2 (3.0 to 3.6) | 2.9 (2.4 to 3.7) |
| Python | iroh | 3 | 2.8 (2.7 to 4.3) | 2.7 (2.6 to 3.0) |
| Python | `lan-tcp` | 3 | 3.0 (2.9 to 3.0) | 2.8 (2.8 to 3.4) |
| Python | `lan-quic` | 3 | 23.3 (22.1 to 23.7) | 21.1 (20.9 to 24.6) |

So on this network neither binding is faster than iroh, which also finds a direct path. The Python times include the start of the program, so compare them only with each other. The Python `lan-quic` is as slow inside one PC, so its limit is aioquic and not the network.

The Linux PC could not dial the Windows PC, over either binding or iroh. The likely cause is the Windows firewall, which had no rule for that program. Nobody has proven that.

The tests run every version 2 scenario of the [kit](../conformance.md) over this binding, with iroh's endpoint forbidden, and then the attacks of section 4:

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_bindings.py interop/python/tests/test_binding_attacks.py
```

The Rust library exchanges files with the Python peer over each binding, in both directions. They share no code: noq and aioquic carry QUIC, and each has its own streams over TCP. Both take and refuse the frames of the fixture:

```sh
cargo test -p peerdrop --features lan-tcp --lib mux::
cargo test -p peerdrop --features lan-tcp --test lan
```

An app calls `peerdrop::lan_quic::LanQuic` or `peerdrop::lan_tcp::LanTcp`. With `NodeOptions::lan_tcp` a `Node` uses `lan-tcp` by itself, as section 5 says. There is no switch for `lan-quic`. The Python side of `lan-quic` is only for tests: aioquic asks for the other peer's certificate behind a switch that it calls "for test purposes only".

## 7. For a reviewer

- One Ed25519 key signs TLS handshakes here and in iroh. Both are TLS 1.3 `CertificateVerify` over their own transcript. Is there a way to use one in the other?
- One lost packet holds back every stream of `lan-tcp`, as TCP keeps the order.
- iroh proves the same key as a raw public key, and here a certificate carries it. An iroh endpoint and a `lan-quic` one refuse each other in the handshake.
- Anybody on the network sees the certificates' sizes and times, not the certificates. Whoever dials an acceptor learns its key. A dialler shows its key only to the peer that it wanted, as with iroh, if it compares inside the handshake. The Rust library does, and the Python peer does over `lan-tcp`. Its `lan-quic` compares afterwards, as aioquic has no place for it.
- A paired peer can name addresses of other devices, or of a program on this one, up to 16, and a forged mDNS record can name a port. When this device next looks for that peer, and the usual way does not answer in time, it opens a TCP connection there and sends the start of a TLS handshake, which names neither device. It goes only to addresses on a local network of this device. The Python peer cannot tell a VPN with private addresses from one. A link can cause the same.
- What still has to happen: this review, and Windows listener verification beside a VPN ([#335](https://github.com/Today20092/peerdrop/issues/335)).

## 8. Cost and head-of-line delay

Measured on 31 December 2026 on a Windows 11 x64 desktop and its Ubuntu WSL 2 kernel (`6.18.58.1-microsoft-standard-WSL2`, x86_64). The HOL benchmarks ran from commit `b962402b`; after rebasing on main, the clean non-Rust baseline in section 9 was re-run at commit `059f7016` (contract `1245c538885e`). **This PC was not idle**: other work (including [#291](https://github.com/Today20092/peerdrop/issues/291)) ran on the same host, so every measurement alternated bindings across 5 rounds and logged CPU load before and after. Arbitrary line-count and standard-library-only goals from early drafts are retired: a peer uses real TLS 1.3, Ed25519, BLAKE3 and transport libraries.

### Code and dependencies

| Binding | Rust impl lines (excl. unit tests) | Rust crates (standalone / added to `peerdrop`) | Python impl lines | Python clean `site-packages` (Win x64 / Linux x64) |
| --- | --- | --- | --- | --- |
| `iroh` | Integrated (`connection.rs` 408) | 325 / baseline | Uses `iroh==2.0.0` directly | 31.71 / 43.80 MiB (8 pkgs with `zeroconf`; 29.18 / 40.02 MiB without) |
| `lan-quic` | 428 (`lan_quic.rs`) | 108 / +8 (`rcgen` + helpers) | 396 + 127 shared (+ `is_local`) | 15.54 / 23.74 MiB (12 pkgs: `aioquic`, `pyopenssl`, `cryptography`, `blake3`, `pynacl`, `ifaddr`) |
| `lan-tcp` | 1,364 (`lan_tcp.rs` 459 + `mux.rs` 905) + shared TLS/race | 42 / +0 over `lan-quic` | 699 (`lan_tcp.py` 221 + `mux.py` 478) + 127 shared | 13.62 / 21.56 MiB (7 pkgs: `pyopenssl`, `cryptography`, `blake3`, `pynacl`, `ifaddr`) |

Dependency counts and Python package sizes come from the saved [Rust crate counts](../../benchmarks/lan-deps-rust-2026-12-31.txt) and clean Python installs ([Windows](../../benchmarks/lan-deps-python-windows-2026-12-31.json), [Linux](../../benchmarks/lan-deps-python-linux-2026-12-31.json)). The Python sizes count each transport's own libraries. Today's Python peer still imports the `iroh` package for its types and errors, so it needs `iroh` installed with either binding and does not save that space yet.

`lan-tcp` has the smallest standalone dependency graph (42 crates in Rust, 7 packages in Python), but requires more than three times the Rust implementation code of `lan-quic` because every peer must build and bound the 8-frame multiplexer of section 3. In Python, `aioquic` already depends on `pyopenssl`, so `lan-quic` installs more packages and bytes than `lan-tcp`.

### Head-of-line delay without packet loss

**Native Rust release build on Windows 11 loopback** ([`crates/peerdrop/examples/lan_hol.rs`](../../../crates/peerdrop/examples/lan_hol.rs), `--rounds 5 --mib 32 --probes 3`, CPU 45% before / 28% after, 15/15 overlapping probes per binding, every file checked byte-for-byte with BLAKE3 and `saved` receipt; [result](../../benchmarks/lan-hol-windows-2026-12-31.json)):

| Workload | Metric (median, min–max over 15 probes) | `iroh` | `lan-quic` (`noq`) | `lan-tcp` (`mux.rs`) |
| --- | --- | ---: | ---: | ---: |
| Slow reader (8 MiB file paused after 64 KiB) | Control offer | 0.67 ms (0.52–1.61) | 0.77 ms (0.47–1.20) | 0.61 ms (0.48–0.99) |
| | 4 KiB file saved | 14.21 ms (9.46–35.56) | 15.48 ms (10.87–218.56) | 13.02 ms (11.46–34.32) |
| Busy bulk (32 MiB file saturating session) | Control offer | 4.57 ms (1.77–18.50) | 3.26 ms (0.65–280.56) | 1.11 ms (0.61–235.89) |
| | 4 KiB file saved | 54.63 ms (29.92–81.29) | 44.28 ms (27.42–319.47) | 26.47 ms (14.22–290.84) |
| | 32 MiB bulk saved (5 runs) | 378.5 ms (328–478) | 565.6 ms (359–712) | 303.2 ms (186–662) |

**Verdict (lossless loopback, native Rust):** No measurable head-of-line disadvantage for `lan-tcp` without packet loss. With a paused reader, all three keep control offers under 1 ms and 4 KiB saves at 13–15 ms, bound by Windows disk commit (`fsync`) rather than the transport. `mux.rs` stops sending `CREDIT` on the stalled stream while sibling streams keep moving. Occasional 236–319 ms single-probe spikes occurred across bindings from background load on this non-idle host.

**Python peer slow-reader test on Linux WSL 2 loopback** ([`scripts/lan_hol.py`](../../../scripts/lan_hol.py), slow-reader mode from `--mode both --mib 8 --rounds 5 --probes 3`, `mtu 1500`; [saved result](../../benchmarks/lan-hol-linux-slow-reader-2026-12-31.json)):

- `iroh`: stalled at 1.25 MiB (`1,245,184` bytes); sibling control RTT 1.45 ms (1.01–2.55), sibling 4 KiB delivered 0.74 ms (0.53–1.36). 5/5 passed.
- `lan-tcp`: stalled at 1.31 MiB (`1,310,720` bytes = 1 MiB window + 256 KiB send buffer); sibling control RTT 0.28 ms (0.23–0.52), sibling 4 KiB delivered 0.14 ms (0.14–0.25). 5/5 passed.
- `lan-quic` (`aioquic 1.10.0`): **failed 5/5 rounds** (`stalled writer did not hit backpressure (wrote 33554432 bytes)`). `lan_quic.py` appends incoming `StreamDataReceived` events into an unbounded `bytearray` (`stream.got`) without applying receive-side flow control to `aioquic`, so a slow reader lets a sender pump all 32 MiB into receiver RAM.

### Head-of-line delay with packet loss

Run inside a disposable Linux network namespace (`unshare --user --map-root-user --net`) on Ubuntu WSL 2 with `ip link set dev lo mtu 1500` and `tc qdisc replace dev lo root netem limit 20000`, using [`scripts/lan_hol.py`](../../../scripts/lan_hol.py) (`--mode bulk --rounds 5 --probes 3`, Python 3.14.0, host CPU 32% before / 16% after, WSL load average 1.9 → 3.2; [raw run log with `tc` packet and drop counts](../../benchmarks/lan-hol-linux-2026-12-31.txt)). Saved results: [`0 ms, 0%`](../../benchmarks/lan-hol-linux-0ms-0pct-2026-12-31.json), [`10 ms, 0%`](../../benchmarks/lan-hol-linux-10ms-0pct-2026-12-31.json), [`10 ms, 2%`](../../benchmarks/lan-hol-linux-10ms-2pct-2026-12-31.json). Setting `mtu 1500` is essential: Linux `lo` defaults to a 65,536-byte MTU, which masks TCP packet loss by ~50× compared to real 1,500-byte Ethernet frames.

| Profile (`mtu 1500`, 5 rounds × 3 probes) | Metric (median, min–max) | `iroh` (Rust QUIC via FFI) | `lan-quic` (`aioquic`) | `lan-tcp` (TLS/TCP + `mux.py`) |
| --- | --- | ---: | ---: | ---: |
| `0 ms, 0%` (32 MiB bulk, 0 drops, 15/15 overlapped) | Control offer | 10.4 ms (6.6–25.9) | 13.6 ms (10.1–18.1) | 9.2 ms (7.0–12.8) |
| | 4 KiB saved | 49.9 ms (43.8–78.5) | 42.7 ms (32.4–57.9) | 62.3 ms (53.5–72.6) |
| | Bulk saved / CPU | 339 ms / 595 ms | 4,708 ms / 4,862 ms | 264 ms / 407 ms |
| `10 ms, 0%` (20 ms RTT, 0 drops / 54,010 pkts, 4 MiB bulk) | Control offer | 14.5 ms (12.0–23.7) | 19.9 ms (12.5–32.2) | 13.8 ms (11.5–90.1) |
| | 4 KiB saved | 56.5 ms (48.5–65.0) | 74.9 ms (67.7–129.6) | 52.8 ms (45.7–204.1) |
| `10 ms, 2%` (20 ms RTT, **883 drops** / 64,561 pkts, 4 MiB bulk) | Control offer | **15.7 ms** (12.4–28.4) | **15.0 ms** (12.0–31.6) | **173.2 ms** (28.5–1,043.9) |
| | 4 KiB saved | **57.3 ms** (51.2–71.7) | **71.2 ms** (52.3–90.5) | **517.3 ms** (66.1–1,991.1) |
| | Bulk saved / CPU | 1,171 ms / 341 ms | 8,628 ms / 1,915 ms | 3,924 ms / 181 ms |

**Verdict (under 2% packet loss):** `lan-tcp` is **9× slower** for small files (517.3 ms vs 57.3 ms on `iroh`) and **12.5× slower** for control offers compared with its delay-only control (173.2 ms vs 13.8 ms), with tail stalls of 1–2 seconds. Its process CPU stayed at only 181 ms across a 3,924 ms transfer, confirming the limiter is kernel TCP in-order reassembly waiting on lost bulk segments. Both QUIC bindings (`iroh` and `lan-quic`) stayed flat at ~15 ms control and ~57–71 ms small-file saves because independent QUIC streams bypass lost bulk packets. On `10 ms`, 13/15 probes overlapped bulk on `lan-tcp` (15/15 on `iroh` and `lan-quic`); the 2 non-overlapping probes ran after bulk ended, making `lan-tcp`'s reported median conservative.

Reproduce:

```sh
cargo run --release --locked -p peerdrop --features lan-tcp --example lan_hol -- --rounds 5 --mib 32 --probes 3
unshare --user --map-root-user --net sh -c '
  ip link set lo up && ip link set dev lo mtu 1500
  tc qdisc replace dev lo root netem limit 20000 delay 10ms loss 2%
  uv run --frozen --project interop/python python scripts/lan_hol.py --mode bulk --mib 4 --rounds 5 --probes 3
  tc -s qdisc show dev lo
'
```

## 9. Independent non-Rust baseline

The Python peer runs as a clean non-Rust pair (both sides `full-peer`, `iroh.Endpoint.bind` forbidden) through the [#175 pair harness](../compatibility/pairs.md#non-rust-python-peer-over-lan-bindings-no-iroh-endpoint):

```sh
uv run --frozen --project interop/python python interop/python/pair_matrix.py --lan-binding lan-tcp
uv run --frozen --project interop/python python interop/python/pair_matrix.py --lan-binding lan-quic
```

- **#175 pair reports (31 December 2026, commit `059f7016`, contract `1245c538885e`):** all 6 jobs (both directions file push, both directions refusal, pending cancel, and folder with empty file/directory) passed with all 7 core capabilities negotiated on Windows 11 ([`lan-tcp`](../compatibility/pairs/2026-12-31-python-lan-tcp-windows.json), [`lan-quic`](../compatibility/pairs/2026-12-31-python-lan-quic-windows.json)) and Ubuntu WSL 2 ([`lan-tcp`](../compatibility/pairs/2026-12-31-python-lan-tcp-linux.json), [`lan-quic`](../compatibility/pairs/2026-12-31-python-lan-quic-linux.json)), on a non-idle host (CPU 20% before / 35% after). Bidirectional Rust ↔ Python interop over both bindings passed 20/20 tests in `cargo test --locked -p peerdrop --features lan-tcp --test lan`.
- **#180 timing baseline ([`trials.md`](../../benchmarks/trials.md#clean-non-rust-lan-baseline-31-december-2026)):** 7 alternating cold link transfers on Windows 11 loopback (non-idle host, CPU 20% before / 35% after), validated by `scripts/trial_report.py`:
  - 4 KiB ([record](../../benchmarks/lan-bindings-python-4k-2026-12-31.json)): `lan-tcp` median **31.2 ms** (p95 33.4 ms, connect 15.6 ms, CPU 31 ms) vs `lan-quic` **38.6 ms** (p95 42.1 ms, connect 21.2 ms, CPU 31 ms).
  - 1 MiB ([record](../../benchmarks/lan-bindings-python-1m-2026-12-31.json)): `lan-tcp` median **41.2 ms** (p95 42.8 ms, connect 14.1 ms, CPU 47 ms) vs `lan-quic` **274.8 ms** (p95 282.0 ms, connect 19.3 ms, CPU 250 ms — 91% of wall time is pure-Python CPU in `aioquic`).
- **Platform limits and failures:**
  - `lan-quic` (Python `aioquic 1.10.0`): server mutual auth relies on `_request_client_certificate = True` ("for test purposes only"); client checks expected `peer_id` only after the handshake; pure-Python QUIC is CPU-bound (~3–7 MiB/s; 32 MiB in 4.7 s lossless); **fails 5/5 slow-reader backpressure trials** due to unbounded `stream.got` buffering.
  - `lan-tcp` (Python `pyopenssl 26.5.1` + `ifaddr 0.2.0`): `ifaddr` cannot distinguish VPN tunnels from physical LAN cards; TCP stalls concurrent control and small files by 9–12× under 2% packet loss; Rust `LanTcp` binds IPv4 only and Windows listener confinement beside a VPN remains open in [#335](https://github.com/Today20092/peerdrop/issues/335).

## 10. Recommendation

Both bindings stay **off by default** and `iroh` stays the common binding. This is a recommendation for the owner, who decides whether either binding is promoted; it does not turn a binding on by default.

| Binding | Recommendation | Why |
| --- | --- | --- |
| `lan-quic` | **Go as opt-in LAN binding; defer enabling by default** | Smallest implementation cost (428 Rust lines, 108 standalone crates vs 325 for `iroh`), matches `iroh` on real LANs (~3 s for 200 MB), and eliminates transport head-of-line delay under packet loss (15.0 ms control / 71.2 ms small file at 2% loss). Defer default-on until the multi-model AI security review of the Ed25519 X.509 identity check ([#169](https://github.com/Today20092/peerdrop/issues/169)) completes. Keep the Python `aioquic` implementation test-only until a production Python QUIC library supports mutual auth and receive-side stream backpressure. |
| `lan-tcp` | **Go as opt-in UDP-blocked fallback only; defer as a general LAN default** | Smallest standalone dependency footprint (42 Rust crates; 13.62 / 21.56 MiB in Python with real OpenSSL TLS 1.3 mutual auth), keeps sibling latency under 1 ms on lossless slow readers via `mux`, and unblocks networks that drop UDP. Defer as a general default because it costs >3× the code of `lan-quic` (1,364 dedicated Rust lines + custom 8-frame multiplexer), degrades small-file latency by ~9× and control latency by ~12.5× under 2% packet loss (with 1–2 s tails), and still needs the AI security review ([#169](https://github.com/Today20092/peerdrop/issues/169)) and two-device Windows VPN listener verification ([#335](https://github.com/Today20092/peerdrop/issues/335)). |
