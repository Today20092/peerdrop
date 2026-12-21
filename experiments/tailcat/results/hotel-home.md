# Hotel Wi-Fi to home Linux, 21 December 2026

The Mac sent 189 MiB to Linux x86_64 using the [manual handoff](../README.md) at da8e4d8, Rust 1.94.0, iroh 1.6.0 and Tailcat v0.8.0. All 18 transfers passed length and receiver SHA-256 checks. Each size used one random payload across three rounds, alternating mode order. [Samples](hotel-home.json) include per-process CPU and peak RSS.

Medians in milliseconds except for the completion range and decimal MB/s. The full transfer includes storage and verification.

| Layer | Mode | MiB | Setup ms | First ms | Verified ms | Verified range ms | MB/s |
|---|---|---:|---:|---:|---:|---:|---:|
| Pipe | Tailcat | 1 | 2249 | 2249 | 4090 | 2980–6191 | 0.256 |
| Pipe | Default iroh | 1 | 47 | 47 | 1303 | 577–1894 | 0.804 |
| Full | PeerDrop | 1 | 186 | 175 | 495 | 411–973 | 2.117 |
| Pipe | Tailcat | 20 | 629 | 629 | 12055 | 11876–13372 | 1.740 |
| Pipe | Default iroh | 20 | 67 | 67 | 6115 | 5722–6450 | 3.429 |
| Full | PeerDrop | 20 | 160 | 200 | 6218 | 6029–6275 | 3.373 |

## Route evidence and limits

The dialer used temporary instrumentation for this run. It classified Tailcat verbose magicsock “now using” messages in memory and sampled Tailscale peer status immediately after iroh and PeerDrop transfers. The stock script omits these extra observations. Only categories were retained.

- Tailcat logged DERP references in every trial. A public direct endpoint was selected in the third small trial and all three large trials. The other two paths are unknown. DERP references alone cannot identify relayed payloads, and a direct selection does not establish how many bytes used it.
- Raw iroh dialed the tailnet address in all six trials. The underlying Tailscale peer showed a direct endpoint after each transfer. The iroh relay was disabled, so upgrade time is inapplicable. Post-transfer snapshots cannot time an underlying Tailscale path change either.
- PeerDrop used local mode. All six first path events reported shared address space, consistent with the tailnet. Tailscale showed a direct endpoint after each transfer. The trace class alone cannot prove the exact destination.

The clocks have different origins. Pipe setup and first byte measure receipt of the marker and next byte after the receiver sees a separate start message. That message can arrive late, as suggested by the near-zero first-byte sample. PeerDrop setup uses the sender trace clock, while first write uses the receiver clock. Do not subtract these medians or interpret them as handshake latency.

Keep Tailcat experimental. The 20 MiB iroh pipe delivered roughly twice the median throughput over the existing tailnet. The different paths, three trials and variable small-file times leave native WAN performance and restrictive NAT success unresolved. Compare both transports without the overlay and with relay transitions instrumented before deciding on fallback support.
