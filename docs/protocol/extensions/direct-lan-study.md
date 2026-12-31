# Direct LAN transport feasibility

**Study for [#165](https://github.com/Today20092/peerdrop/issues/165). No binding is enabled by default.**
On 2026-12-27 the owner chose to try both. [`lan-tcp` and `lan-quic`](lan-bindings.md) are
specified and built. This page keeps the reasons and the earlier probes.
Keep [iroh as the common binding](../conformance/profiles.md). Investigate direct QUIC first.
A reliable TLS byte stream by itself lacks the independently stoppable streams of
[§2.1](../peerdrop-v2.md#21-what-a-transport-must-give). Adding those semantics to TCP
requires a separate multiplexing design and evidence.

## Library inventory

These are versioned API readings. None of the calls below have been run by this study.
The application must require both identities, verify the expected peer and the negotiated
application protocol, and reject absent credentials. A certificate request alone proves
neither the remote identity nor an equivalence to iroh's endpoint ID.

| Stack | Identity and protocol selection | Independent stream ends and cancellation | Limits and missing evidence |
| --- | --- | --- | --- |
| [quic-go 0.54.0](https://pkg.go.dev/github.com/quic-go/quic-go@v0.54.0) with [Go 1.24 TLS](https://pkg.go.dev/crypto/tls@go1.24.0#Config) | `tls.Config` supplies `NextProtos`, certificates and `ClientAuth`. Check the TLS state from `Conn.ConnectionState()` on both ends. | [OpenStreamSync and OpenUniStreamSync](https://github.com/quic-go/quic-go/blob/v0.54.0/connection.go#L2350-L2385) accept a context. Close the write side for FIN. [CancelRead and CancelWrite](https://github.com/quic-go/quic-go/blob/v0.54.0/stream.go#L117-L126) stop or reset separately. | [Incoming stream counts and receive windows](https://github.com/quic-go/quic-go/blob/v0.54.0/interface.go#L119-L158) are configurable. Test aggregate memory, code mapping, cancellation while flow-controlled and interface changes. |
| [Go 1.24 TLS/TCP](https://pkg.go.dev/crypto/tls@go1.24.0#Conn) | Same TLS configuration and negotiated protocol check. `HandshakeContext` bounds setup. | Deadlines and `CloseWrite` apply to the connection. No native per-operation FIN, stop, reset or independent stream credit. | Need a bounded frame scheduler, per-stream windows and cancellation above TLS. TCP loss can still stall siblings. No mux selected. |
| [.NET 9 QuicConnection](https://learn.microsoft.com/en-us/dotnet/api/system.net.quic.quicconnection?view=net-9.0) | Check `IsSupported`, `RemoteCertificate` and `NegotiatedApplicationProtocol`. Configure client and server TLS authentication and require successful validation on both ends. | `OpenOutboundStreamAsync` and `AcceptInboundStreamAsync` take cancellation tokens. [QuicStream](https://learn.microsoft.com/en-us/dotnet/api/system.net.quic.quicstream?view=net-9.0) has `Id`, `CompleteWrites` and directional `Abort`. | [Connection options](https://learn.microsoft.com/en-us/dotnet/api/system.net.quic.quicconnectionoptions?view=net-9.0) bound inbound uni/bidirectional streams. Platform support, flow windows and independent reset timing need runtime tests. |
| [.NET 9 SslStream](https://learn.microsoft.com/en-us/dotnet/api/system.net.security.sslstream?view=net-9.0) over TCP | Set `ApplicationProtocols` in [client](https://learn.microsoft.com/en-us/dotnet/api/system.net.security.sslclientauthenticationoptions?view=net-9.0) and [server](https://learn.microsoft.com/en-us/dotnet/api/system.net.security.sslserverauthenticationoptions?view=net-9.0) options. Request, require and validate a client certificate on the server. | Cancellable reads and writes still share one byte stream. No independent per-file stop or reset. | Bound buffering in the proposed mux. The safety of reusing a connection after an interrupted frame is untested. |

## Offline mapping exercise

Count control opens separately from zero at each endpoint. Map initiator ordinal n to 4n and
acceptor ordinal n to 4n+1. The opener assigns the ordinal before dispatch. A late first
byte cannot change the mapping. Never count data streams, reuse a reset number or derive a
proof input from the arrival order. QUIC already assigns these numbers. A different transport
would need an explicit, validated association. Keep [proof inputs](../peerdrop-v2.md#83-proofs)
and the [session engine](../conformance/driver.md) unchanged.

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_direct_stream_map.py interop/python/tests/test_v2_contract.py::test_header_layout
```

[These tests](../../../interop/python/tests/test_direct_stream_map.py) use arbitrary handles
and real header and body readers. A clean short end identifies a failed item under
[§7.6](../peerdrop-v2.md#76-stopping-a-stream). A reset before the header identifies no item.
Neither can complete a file. Test concurrent transfers with separate bounded queues, late headers,
flow saturation, stop and reordering on both real stacks before recommending a binding.
An authenticated identity mapping, invitation format, policy enforcement before network access
and measured interoperation are open [extension decisions](../../extensions.md).

## What the Linux probe established

On 2026-12-26 on Ubuntu 26.04.1 x86-64, a [C probe](../../../interop/studies/quic.c) used
[OpenSSL QUIC](https://docs.openssl.org/3.5/man7/openssl-quic/) 3.5.5 on loopback.
A [Python driver](../../../interop/studies/direct.py) generated the binary vectors with the existing
Python encoders, decoded each control frame, and ran the probes in a fresh network namespace.
Neither process loaded iroh. Both QUIC endpoints use the same C source and share the expected
bytes. This checks transport behavior. It does not establish independent peer conformance.

```sh
# Linux with Bubblewrap, GCC, OpenSSL 3.5 headers and a matching library
uv sync --frozen --project interop/python
sh interop/studies/isolated.sh direct
```

| Case | Observation |
| --- | --- |
| Identity and ALPN | Each end required a fresh Ed25519 certificate from its single trusted peer and compared the actual public key with the expected one before accepting frames. A different expected key stopped either side. Omitting the client certificate failed at the server. An offer of only `/peerdrop/1` failed selection. This lab offers only one protocol at a time. |
| Baseline push | Two hellos with no capabilities, offer, scripted acceptance and complete on stream 0. Unidirectional stream 2 matched the PDD2 header, 8,192 generated bytes, BLAKE3 trailer and exact FIN. Only `received` was exercised. |
| Separate stream probes | Openers obtained 0, 1, 4, 5 in turn. Sender reset and receiver stop used code 0 while a sibling stayed usable. In [OpenSSL 3.5.5](https://github.com/openssl/openssl/blob/openssl-3.5.5/ssl/quic/quic_impl.c#L4032-L4050), an automatic reset can appear local after [STOP_SENDING](https://docs.openssl.org/3.5/man3/SSL_free/). The check also requires a failed subsequent write and the right error code. |
| Connection end | The observer checked a remote application close of 0 for success and 1 when a 4,097-byte greeting was announced. No oversized payload was read. |
| TLS/TCP | CPython with OpenSSL 3.5.10 checked both exact certificates and refused missing ALPN before a greeting. With reads withheld and 8 KiB requested socket buffers, the writer hit backpressure. The receiver had to read 20,480 bytes including the pending write before reaching a control marker. This is an observation on one kernel, never a required window. |

Three fresh runs of the 8 KiB QUIC case took 120.1, 121.6 and 119.8 ms including process
startup, handshake, file comparison and shutdown. The unstripped probe was 32,272 bytes.
The system shared objects for SSL and crypto were 1,114,280 and 6,390,624 bytes. That excludes
the compiler, Python, libc and other system dependencies. These numbers cannot predict LAN speed,
installation cost on another OS or the time for a developer to write a peer.

### Two QUIC stacks on one persistent connection

The [optional Python client](../../../interop/studies/cross_quic.py) used aioquic 1.10.0,
Python 3.14.0 and a separate environment without iroh. OpenSSL remained the server.
The client checked certificate validation, the exact Ed25519 leaf from the
[handshake event](https://github.com/aiortc/aioquic/blob/1.10.0/src/aioquic/quic/events.py#L53-L72),
ALPN and a fresh handshake before sending a greeting. This version's
[client-certificate request switch](https://github.com/aiortc/aioquic/blob/1.10.0/src/aioquic/tls.py#L1509)
is marked for tests only. This study makes no recommendation to use aioquic as a server.

* Both endpoints negotiated only `multi_transfer` on stream 0. The Python initiator opened
  operation 4 and sent 8,192 bytes on stream 2. C compared the entire framed file including
  its digest and end before replying `received`.
* The C acceptor then opened operation 1 and sent a different 4,097-byte file on stream 3.
  Python parsed the offer and PDD2 header, verified the body, trailer, FIN and exact bytes
  before reporting `received`. Both sides ended their operation streams and stream 0.
  The server checked a remote application close of 0.
* Three repeat runs took 225.8, 209.6 and 214.6 ms from starting the server through shutdown.
  The isolated Python site-packages directory occupied about 24 MB excluding the interpreter
  and system libraries. This measures one scripted exchange on loopback. Both tests share
  generated inputs. The C process compares known frames. No user file, durable save,
  independent PeerDrop implementation or physical LAN is claimed.

```sh
work=$(mktemp -d)
uv venv --no-project --python 3.14 "$work/peer"
uv pip install --only-binary :all: --python "$work/peer/bin/python" aioquic==1.10.0 blake3==1.0.12 pynacl==1.6.2 cryptography==51.0.1
STUDY_VENV="$work/peer" sh interop/studies/isolated.sh cross_quic
```

### Decisions

**QUIC decision.** Continue to an independent minimal sender and receiver using the
[driver boundary](../conformance/driver.md). Check pinned key extraction on both platforms,
early termination, reordering, stale addresses, flow-control saturation and policy loss.
The lab does not approve an identity profile or test all seven capabilities. Run the
[build trial](../agent-build-trial.md) and [pair evidence](../compatibility/pairs.md) separately.

**TCP decision.** Defer a second binding. A candidate multiplexer must reserve capacity for
control, bound connection and per-stream queues, release credit only as a consumer drains,
interrupt queued writes on cancellation, distinguish FIN from reset, and measure the delay to a
sibling during loss. No scheduler can recall data already written to a single TCP stream.
Test one stalled file beside a short offer under the same conditions as QUIC.

**31 December 2026 update:** The cost comparison, lossless slow-reader and 2% packet-loss
head-of-line measurements, clean non-Rust baseline reports and per-binding go/defer decisions
are now in [`lan-bindings.md`](lan-bindings.md#8-cost-and-head-of-line-delay).

## Discovery proposal for review

Use separate, opt-in endpoints for the draft `lan-quic` and `lan-tcp`
[profiles](../conformance/profiles.json). For discussion, repeat `x-lan-quic` for a UDP socket
or `x-lan-tcp` for a TCP socket with the same IP, port and escaping grammar as
[`a`](../peerdrop-v2.md#101-links). Reserve `a` and the existing DNS-SD record for actual iroh
listeners. A dual publisher may include both. Never put a raw QUIC endpoint in a legacy slot.
The [legacy parser test](../../../interop/python/tests/test_direct_stream_map.py) checks that these
new names are ignored and a broken escape is still refused. An old writer may drop the new hints.

For private trials only, use distinct DNS-SD service types such as `_pd-quic._udp.local.` and
`_pd-tls._tcp.local.` with the existing base32 identity as instance name, service port, and
version and revision TXT as in [§10.2](../peerdrop-v2.md#102-the-local-network). No allocated
service name is claimed. Omit tokens, paths, labels and relay hints. Expire records on withdrawal,
TTL or interface change. Recheck reachability on an allowed attached interface before dialing.
Without that platform guarantee decline `local_only` before any lookup or socket. No automatic
public discovery. A stale hint can fail, and a wrong identity stops the attempt. Never weaken
the requested policy, change protocol after refusal or grant access from a discovery result.
