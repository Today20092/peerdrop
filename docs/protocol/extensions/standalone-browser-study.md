# Can a standalone browser start a PeerDrop session?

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
