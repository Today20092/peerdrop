# Where the verification kit changes transport

The [local runner](../../../interop/python/peerdrop_kit/script.py) asks a driver for a peer, an
endpoint, its hints, and a connection. Iroh is the default. The [simulation](../../../interop/python/tests/test_binding_driver.py)
runs the same sender, frames, scenario steps, file comparison and final result check in one process.
It models small initiator pushes only. Never count it as evidence for a binding.

| The driver supplies | What the session can rely on |
| --- | --- |
| Authenticated remote identity and current paths | Check identity against the invitation. Enforce policy before lookup, on the connection and as paths change. A simulation supplies synthetic facts only. |
| Bidirectional control | Ordered bytes in each direction. Stream zero opens the session. Initiator stream n uses 4n and acceptor stream n uses 4n+1. Use this logical number unchanged in [§8.3 proofs](../peerdrop-v2.md#83-proofs). |
| One-way file streams | Preserve boundaries, order within each stream and independent flow control. Await writable capacity. Never turn an interrupted write into a finished stream. |
| End, stop, reset, close | Distinguish a clean end, a short body, a receiver stop, a reset with code and connection loss. Cancel pending operations and close owned endpoints on failure. The script can still return no message for either end or interruption. |

The session owns consent, limits, capability negotiation, item integrity, progress, retry and
receipts. The storage adapter owns retained bytes and commit. A foreign bridge has a separate
session on its external leg. No public Rust API or wire change is implied.

Run `uv run --frozen --project interop/python pytest -q interop/python/tests/test_binding_driver.py`.
The two drivers cover a saved file and a decline. The simulation separately checks short data,
control numbering and reset. External adapters, multiple operations, late headers, reset before
header, stop, cancellation, full queues, retry, binding identity and path changes still need
real transport coverage. Test mobile backgrounding and handover on devices. Compare throughput,
allocations and memory before moving the production engine.
