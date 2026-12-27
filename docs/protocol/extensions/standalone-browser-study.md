# Can a standalone browser start a PeerDrop session?

On 2026-12-27 the owner chose to try it. [`rtc`](rtc-binding.md) is that experiment, off by default.
The study below is as it was written before.

**Decision for this study.** Keep the [current page](../../../interop/web/README.md) on iroh.
Defer a standalone binding. The [existing WebRTC draft](x-webrtc.md) starts with a working,
authenticated QUIC session. It cannot connect a WebRTC-only browser to an iroh-only application.

| Path | Needed before the first hello | Control and payload | Evidence or gap |
| --- | --- | --- | --- |
| Current browser | Page assets, a usable relay and an iroh endpoint that authenticates its peer | QUIC over a relay for both | [Published browser samples](../compatibility/README.md) cover two storage modes. They are partial. |
| Optional data upgrade | Everything the current page needs. Both hellos must then negotiate the experiment. | Keep QUIC control. A WebRTC data channel would carry file streams after the upgrade. | [Existing decision](../../benchmarks/browser-direct.md) defers this path pending device measurements. No standalone signaling is provided. |
| Standalone proposal | Explicit invitation, common signaling method, allowed ICE configuration and an independently reviewed association of authenticated endpoint identities to this connection | Carry both control and data without an earlier PeerDrop session. Both endpoints would need this new binding. | No implemented binding or measured pair. Establish identity and policy before sending a hello. Do not reuse discovery labels as proof. |

## Policy decisions before network activity

The table applies to **transfer connections**. Hosting a page and fetching its assets have a
separate network cost. A page that depends on a public download cannot promise offline bootstrap.
Before opening an endpoint or gathering candidates, check [§5](../peerdrop-v2.md#5-route-policy).
If the selected binding cannot enforce the requested policy, stop and explain the missing guarantee.
Intersect both policies after hello and stop on a path change that breaks the result.

| Policy | Current page | Upgrade draft | Standalone decision and condition to proceed |
| --- | --- | --- | --- |
| `auto` | Use the existing relay path when available. | Defer under [#34](https://github.com/Today20092/peerdrop/issues/34). | Defer until two implementations demonstrate identity, consent, bounded memory, retry and measurable benefit across LAN and WAN. |
| `direct_only` | Refuse before dialing. File bytes require the relay. | Signaling may use a relay in principle. This page cannot enforce a separate direct payload path. | Defer until direct-only payload can be enforced before sending and through ICE restart and path changes. A failed direct path cannot fall back to relayed bytes. |
| `local_only` | Refuse before dialing. No relay is permitted. | Cannot bootstrap through the page's existing relay. | Defer until offline assets, local signaling, no public lookup or ICE services, and verified attached-network paths can be demonstrated. Host candidates alone cannot prove this. |
| `private_only` | Refuse with the page's default public relays. A test relay override is no owner policy. | Would need private bootstrap as well as private candidate services. | Defer until both owners' lists constrain signaling, lookup and relaying. Prove no automatic public service runs on startup or reconnect. |

The [WebRTC API](https://www.w3.org/TR/webrtc/#rtcicetransportpolicy-enum) offers `all` or
`relay` as ICE transport policies. Neither expresses PeerDrop's local-network rule.
[Selected candidate pairs](https://www.w3.org/TR/webrtc/#dom-rtcicetransport-getselectedcandidatepair)
help observe an existing path. They cannot prevent an earlier lookup.
[Data channel closure](https://www.rfc-editor.org/rfc/rfc8831.html#section-6.7) uses stream resets.
Prove clean end, stop, premature end and independent cancellation under the
[driver contract](../conformance/driver.md). Limit message chunks using
[maxMessageSize](https://www.w3.org/TR/webrtc/#dom-rtcsctptransport-maxmessagesize) and
bound pending writes with [bufferedAmountLowThreshold](https://www.w3.org/TR/webrtc/#dom-rtcdatachannel-bufferedamountlowthreshold).
Measure peak memory on both ends.

## Storage and evidence required

Probe storage before promising a receipt. The [existing storage rules](../../../interop/web/README.md#what-it-keeps)
allow `saved` after a verified OPFS commit. Recovery depends on that origin keeping both state
and file. Private windows may erase it at close. A download handoff yields at most `received`,
without `pause`, ranges or restart recovery. If the requested guarantee is unavailable, decline
before taking bytes. A change of binding cannot improve a storage claim.

For each allowed path, run both directions on independent browser and native peers. Include
a lost receipt, policy loss, unavailable storage, interrupted write, tab reload, consent refusal,
and stale signaling. Compare cold setup, time to verified delivery, CPU and memory with the current
page on real devices. Keep browser family, network and storage separate. The offline
[route fixtures](../fixtures/routes-v2.json) establish policy intersections only.
Use the [extension process](../../extensions.md) before any implementation becomes a common binding.

## Standalone experiment for review

`pd-rtc-lab/0` identifies this study alone. It is neither a v2 capability nor the
[`x-webrtc` upgrade](x-webrtc.md). Keep it out of production discovery and negotiation.
The [network measurement gate](../../benchmarks/browser-direct.md) and independent identity,
signaling and consent review still apply. A user cannot select this path in the existing page.

1. **Before gathering.** Require explicit consent for connection discovery, a shared binding,
   permitted signaling and a nonexpired invitation with an expected identity. A QR or manual
   exchange needs a return path for the answer. A service-assisted pair must explicitly choose
   the same service, namespace and retention terms. An unavailable service ends this attempt.
   A user can start a new manual attempt. There is no implicit directory, public TURN or relay.
2. **Before hello.** Require reviewed evidence that the expected endpoint controls this exact
   connection and its current DTLS fingerprint. A QR display name, a self-reported identity and
   seeing a fingerprint in signaling cannot supply that evidence. A mismatch, replay, changed
   identity, unknown origin or unsupported channel stops the attempt. The evidence format is
   deliberately undecided. No authentication can be inferred from passing a synthetic case.
3. **During a session.** Intersect both policies. Stop writes before any ICE restart or route
   change, recheck the path and association, and close if continuity is unavailable. A permission
   to discover or connect is separate from a person's decision to receive an offer.
4. **Cleanup.** Close unused channels, free queued bytes, release the connection and discard
   temporary signaling on timeout, cancellation or page loss. A signaling operator can observe
   addresses, timing and rendezvous identifiers. It can see descriptions and candidates sent
   in the clear. A QR can be copied. Never log these values, tokens, file names or fingerprints.

### Trace format

The [JSON Schema](../../../interop/studies/channel.schema.json) describes synthetic decisions
and channel observations only. The [vectors](../../../interop/studies/channel-cases.json)
overlay one change on `base`. Each row contains a name, the change and the expected result.
`review-fixture` stands in for a successful external decision in a test. No live input can
assert it. `auto` is the sole modeled policy. A stricter request ends before candidate gathering.
A service or fingerprint failure cannot trigger a fallback.

Each event begins with its operation and an opaque SCTP handle. `open-i` and `open-a` add a
logical control number from the opener's sequence 0, 4, … or 1, 5, … respectively. Preserve the
number for [proofs](../peerdrop-v2.md#83-proofs) regardless of physical handle or arrival order.
Use reliable ordered channels only. A `data` handle carries one PDD2 stream in one direction,
independent of control. The receiver would need a bounded reassembler across message boundaries
and must reject reverse payload. This trace does not encode PDD2 bytes.

For the trial cap each message at the smaller of 16 KiB and the SCTP limit. `queue` and `drain`
carry byte counts. Pause at 64 KiB of queued bytes per channel or before an enqueue would
exceed it. Resume at 16 KiB or below. Other channels may keep moving.
Allow six live handles at most, bounding the modeled queues to 384 KiB and each trace to 64
events. Browser internals and receiver buffers still need separate measurement. `fin` requires
a drained queue and an explicit normal end. Unexpected close is `lost`. Stop and reset discard
pending data and leave siblings usable. Reusing a handle is outside this small profile.
No trace outcome indicates that a file was saved.

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_standalone_browser.py
```

## Isolated browser measurements

The [generic probe](../../../interop/studies/channel.js) runs two peer connections on one
temporary page with no ICE servers. It passes descriptions in memory. It never sends a
PeerDrop frame or touches the shipped page. A separate byte test generates 1 MiB in 16 KiB
blocks and checks the incremental [JavaScript BLAKE3](https://github.com/paulmillr/noble-hashes)
result against Python. The minified probe with that dependency was 15,442 bytes, or 5,911
bytes with gzip level 9. This bundle has no iroh or WebAssembly. It excludes identity
verification, signaling services, storage, a PeerDrop session and the test runner.

Linux x86-64, 2026-12-26, loopback as the only interface, one engine at a time.
All nine local digest checks matched. Times include generation and hashing in the same page.

| Engine | Three local trials in ms | ICE outcome | Policy evidence |
| --- | --- | --- | --- |
| Chromium 159.0.8154.6 | 41.1, 7.3, 14.3 | Timed out gathering the offer after 12 s | No selected path |
| Firefox 159.0 | 19, 7, 11 | Timed out during local ICE setup after 12 s | No selected path |
| WebKit 27.2 on Linux | 34, 8, 5 | No candidate for the offer | No selected path |
| Safari, mobile and installed PWA | Untested | Untested | No policy claim |

The [queue control](../../../interop/studies/channel-control.js), loaded separately from
the measured bundle, uses an in-page MessageChannel with simulated backpressure.
It exercises the same byte loop even if ICE fails. Each engine verified 1 MiB,
paused 21 times with a 65,536-byte peak and released the receiver's handlers when
the sender closed while blocked. The pauses are properties of this model.

No engine delivered file bytes over a WebRTC data channel in this setup. The local test gives no
network throughput, authentication, storage, NAT or LAN result. Loopback eligibility is a poor
proxy for device reachability. Keep the binding deferred. Compare two independent clients,
browser to browser and native to browser, on real approved networks under #34 before a decision.

### Reproduce

Use the Linux prerequisites in the [LAN study](direct-lan-study.md) and a headless Playwright
browser build with its system libraries. Build in a scratch directory. The runner uses the
project environment unless `STUDY_VENV` points to a matching Playwright Python environment
with blake3 installed. Chromium used Playwright 1.66.1. The other two used 1.65.0.

```sh
work=$(mktemp -d)
npm install --prefix "$work" --no-save --ignore-scripts --no-package-lock @noble/hashes@2.5.1 esbuild@0.28.2
NODE_PATH="$work/node_modules" "$work/node_modules/.bin/esbuild" interop/studies/channel.js \
    --bundle --minify --platform=browser --outfile="$work/bundle.js"
sh interop/studies/isolated.sh channel chromium /path/to/chrome-headless-shell "$work/bundle.js"
```

Use `firefox` and its executable, or `webkit` and its `pw_run.sh`, for the other engines.
The [runner](../../../interop/studies/channel.py) exits 3 for an unavailable or incomplete
channel. Exit 0 requires both directions to finish, both digests to match and the queue
bound to hold. Inspect the local byte timings separately in either case.
