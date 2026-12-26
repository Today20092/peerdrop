# Direct LAN transport feasibility

**Study for [#165](https://github.com/Today20092/peerdrop/issues/165). No binding is enabled.**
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
