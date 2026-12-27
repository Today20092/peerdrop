# What this repo does

PeerDrop lets two programs agree on a file transfer, check bytes and report what reached
the destination. This review covers the [#164](https://github.com/Today20092/peerdrop/issues/164)
studies after `00b94cc`, their fixtures and the Python paths they exercise. It assumes
one local test runner, two peers per transfer, overlapping preview requests and one
browser at a time. No provider, account or external device is required.

## Must fix

1. **A stopped preview could leave an uncounted read.** [Python budget](../../interop/python/peerdrop_py/v2/preview.py#L229)
   - **What** — A shared limit caps the number of pictures a sender reads at once.
   - **Problem** — Timing out or cancelling the wait returned a place while the file was still open. A second session could start another read.
   - **Fix** — [PR #199](https://github.com/Today20092/peerdrop/pull/199) releases the place when the worker finishes. Both regression cases failed before the fix and now see `busy` until the worker ends.
   - **If skipped** — Repeated slow requests can exceed the advertised two reads.

2. **A worker scheduled cleanup on the wrong thread.** [Python callback registration](../../interop/python/peerdrop_py/peer.py)
   - **What** — iroh calls Python when the connection path changes.
   - **Problem** — When a Rust worker dropped a callback, the generated iroh 2.0.0 binding used `call_soon` from that worker. Five existing preview cases raised callback errors in asyncio debug mode on the base and on #199.
   - **Fix** — [PR #208](https://github.com/Today20092/peerdrop/pull/208) uses [thread-safe scheduling](https://docs.python.org/3/library/asyncio-eventloop.html#asyncio.loop.call_soon_threadsafe) on the registered fallback. The regression observes a task starting, being cancelled and releasing its resources.
   - **If skipped** — A transfer may finish while callback cleanup fails. Turning off debug mode hides the diagnostic.

3. **The simulated meeting could choose a public service without agreement.** [Decision table](../protocol/extensions/rendezvous-cases.md)
   - **What** — Each side selects a service and namespace.
   - **Problem** — The original model could match on public P when the chosen services were A and B and both lists also contained P.
   - **Fix** — Require the same explicit choice before a query. The disagreement and namespace cases observe zero contacts.
   - **If skipped** — The test would bless an unintended lookup. This finding concerns a model. No meeting service ran.

4. **An early cancellation could pass for a checksum refusal.** [LocalSend adapter](../../interop/studies/localsend.py#L191-L196)
   - **What** — The test receiver sends a simulated 422 after an upload and expects the sender to cancel.
   - **Problem** — Preparing a session then cancelling it could satisfy the old test without uploading any bytes.
   - **Fix** — Require registration, preparation, the expected upload and only then cancellation. A [negative test](../../interop/python/tests/test_study_lab.py) rejects the shortened sequence.
   - **If skipped** — A release that never attempted the upload could earn a passing result.

5. **A paused browser queue could resume too soon.** [Trace checker](../../interop/python/tests/test_standalone_browser.py#L43)
   - **What** — A sender that fills its 65,536-byte queue waits until at most 16,384 bytes remain.
   - **Problem** — The checker let another byte through when 16,385 remained.
   - **Fix** — Track the pause per handle. Exercise both sides of the boundary and let a sibling continue.
   - **If skipped** — A trace could pass even though it ignored the resume threshold.

## Should fix

6. **Two tests kept a reader open.** [Pairing test helper](../../interop/python/tests/test_v2_pair.py#L31)
   - **What** — A pipe simulates a file that stops producing bytes.
   - **Problem** — Two interruption cases failed when resource warnings were treated as errors.
   - **Fix** — Share one context manager that closes the writer first, then the reader, including on failure.
   - **If skipped** — Repeated runs leak file handles and make cleanup warnings hard to trust.

7. **A stopped helper could leave its pipes open.** [Process owner](../../interop/studies/lab.py#L40)
   - **What** — The Linux runner starts processes for each disposable transfer.
   - **Problem** — Waiting for the process to end left its Python pipe objects open.
   - **Fix** — Use the process context manager on both exit and termination. Assert that the child ended and both pipes closed.
   - **If skipped** — A later case can inherit a resource warning from an earlier one.

## Verification

On Linux, 290 focused Python tests passed with warnings treated as errors. The first
command below uses the [pinned PeerDrop command](../protocol/compatibility/bridges/targets.json)
via `PEERDROP_CLI`. The 245 cases there, plus the 4 helper tests, 13 storage cases,
25 selected link and recovery checks and 3 endpoint checks are separate counts.
The linked studies contain the other commands and limits.

```sh
uv run --frozen --project interop/python pytest -q -W error interop/python/tests/{test_independence,test_offline_handoff,test_direct_stream_map,test_v2_deadlines,test_standalone_browser,test_bridge_results,test_text_intent,test_v2_preview,test_v2_pair,test_v2_pair_consent,test_app_contract,test_rendezvous_cases}.py interop/python/tests/test_v2_contract.py::test_header_layout
uv run --frozen --project interop/python pytest -q -W error interop/python/tests/test_study_lab.py
```

A temporary copy combining the studies, #199 and #208 passed **132** selected tests
with `PYTHONASYNCIODEBUG=1` and `-W error`. This overlaps the run above.
The two runtime fixes have their own reviews. The remaining fixes are in the studies.

| Study | Reproducible result | Still open |
| --- | --- | --- |
| [#165](../protocol/extensions/direct-lan-study.md) | Two QUIC stacks exchanged generated files both ways on one connection. A slow TCP reader delayed a control marker. | Independent full peers, LAN measurements and a decision on multiplexing |
| [#166](../protocol/extensions/standalone-browser-study.md) | Three engines checked bytes and bounded a simulated queue. None established a WebRTC path here. | Real networks, authentication, storage and device coverage |
| [#170](../protocol/routerless-handoff.md) | Two invitations delivered the expected bytes. Decline and a stale identity did not. | Physical hotspot, camera, permission and radio trials |
| [#171](../protocol/extensions/text-and-previews.md) | Both models agreed on 31 text decisions. Two adapters passed 39 preview vectors each. | A pinned Rust vector helper, independent UX, decoder measurements and consent review |
| [#172](../protocol/compatibility/bridges.md) | Three pinned commands. LocalSend in both directions and sendme to PeerDrop, with separate decisions. | Reverse sendme, discovery on devices and production storage |
| [#181](../protocol/extensions/receive-grants.md) | Pairing alone still asks. Revocation tests passed. | Maintainer decision and independent review |
| [#184](../adr/0003-offline-delivery.md) | Compared direct options with holder and provider storage. Checked unsupported holder messages. | Decision on the proposed deferral and any independent holder trial |
| [#187](../protocol/extensions/rendezvous-review.md) | Simulated contacts and endpoint limits passed. | Service design approval, outside review and two networks |

## Verdict

The fixes address the reproduced failures. Keep every proposed binding and permission out
of default behavior. A lab transfer supplies evidence only for its recorded direction.

## Not checked

No live user data, real PIN, hosted provider, public rendezvous, mobile hardware or independent
cryptography review. The local run did not include the full parallel Rust, browser and site build.
It did not review unrelated release infrastructure, other applications as a whole or new changes
on other branches.
