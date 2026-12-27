# Where the verification kit changes transport

The [local runner](../../../interop/python/peerdrop_kit/script.py) asks a driver for a peer, an
endpoint, its hints, and a connection. Iroh is the default. The [simulation](../../../interop/python/tests/test_binding_driver.py)
runs the same sender, frames, scenario steps, file comparison and final result check in one process.
It models small initiator pushes and individual stream operations. Never count
it as evidence for a binding.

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
Both drivers play the same scenarios to the same result.

| Scenario | Result at the sender |
| --- | --- |
| A file, and a decline | Saved, and `user_declined` |
| A cancel by the sender or the receiver | Cancelled |
| A full disk at the receiver | Failed, `storage_full` |
| A file that changed after the offer | Failed, `not_received` |
| A connection that is lost, then a retry of the same delivery | Not delivered, then saved |

A simulation that offers only a public relay shows that the session enforces the policy.
A peer that answers `local_only` gets no offer, and the file ends as not delivered.

Both drivers also cover these stream cases.

| Case | Required observation |
| --- | --- |
| Simultaneous control streams | Two from the initiator and one from the other side keep independent bytes and numbers 0, 4 and 1. |
| Late data header | Another file can pass it. Stop the late stream at the first-message deadline. |
| Reset before the header | Forget that stream. A clean end partway through a header is malformed. |
| Receiver stop | The writer sees stop code 0. |

The [Python reader](../../../interop/python/peerdrop_py/v2/session.py) handles
single and persistent transfers. It bounds unfinished headers and ready results
to 32 each, even if the transport releases its own stream credit early. A
socketless test reduces the limit to two and checks that a reset frees space
for a third. The [Rust reader](../../../crates/peerdrop/src/v2/streams.rs)
tests the deadline on real loopback streams. Both tests shorten the 30 s clock.

The simulation has no path migration, relay, packet loss, endpoint authentication
or congestion window. It tests queue pressure separately from real transport
flow control. Use live endpoints for identity and connection changes,
and devices for mobile backgrounding and handover. The current production
binding remains iroh.
