# Internal review of transfer changes, 18 December 2026

We reviewed the changes based on `452775e` in the Rust library, CLI, browser
peer and independent Python peer. The review focused on what an authenticated
sender, a stale local file, a failed write or a repeated command could cause.
It included a separate read-only review of the base revision. It does not
replace the [independent review required for release](../benchmarks/release-verification.md).

## What changed

| Boundary | Safeguard and evidence |
| --- | --- |
| Browser approval and cancellation | Different authenticated peers can choose the same delivery ID. Incoming controls now use the peer and ID together, in a namespace separate from outgoing work. The page removes a withdrawn question and the host releases its pending answer. See the [two-sender and withdrawn-question tests](../../interop/python/browser/test_browser.py). |
| CLI approval | [A selection](../commands.md#accept-only-the-files-you-need) belongs to one pending question. Only one local command can answer it at a time. Unknown and ambiguous paths fail the entire choice. A path never expands to descendants or matches a sender's ID. An older server or a pairing prompt cannot mistake a selection for blanket consent. In the [CLI tests](../../crates/peerdrop-cli/tests/cli.rs), two one-byte files out of 63 cost two bytes of the grant. No retry was suggested after the receiver forgot this selection. |
| Optional greeting labels | The v2 sender or fetcher can leave out the device and application labels. The authenticated peer ID, network route and file names remain visible to the other endpoint. [Retry and pairing tests](../../crates/peerdrop-cli/tests/cli.rs) check that a retry keeps the omission and a revoked pairing still fails. |
| Reusing a local file | Reuse is opt-in and scoped to a peer, destination and path. A matching length and timestamp only permit a check. A separate draft becomes a partial file only after its actual digest matches. [Folder tests](../../crates/peerdrop/src/folder.rs) cover altered content and interrupted copies. [Range tests](../../crates/peerdrop/tests/v2_ranges.rs) cover unrelated senders and locally created files. |
| Sender-side range cache | A receiver can reuse an earlier version without requesting the changed group. A new offer checks the source bytes before trusting the cached root, even when an edit preserved length and timestamp. The [two-version regression test](../../crates/peerdrop/tests/v2_ranges.rs) previously got two saved receipts for the old bytes. It checks that both versions arrive. Keep sources stable for the duration of a send. |
| Fetching a changed share | The sender checks newly prepared hashes against the original offer before it repeats a delivery ID. If both hashes are known and differ, the receiver needs fresh consent under [§6.9](../protocol/peerdrop-v2.md#69-fetch). The [CLI test](../../crates/peerdrop-cli/tests/cli.rs) checks the old copy stays intact and a separate fetch saves the edited bytes. |
| Quotas | A decision reads each charged record once under the reservation lock. A missing charge for a listed use or a running stream fails closed. The [accounting tests](../../crates/peerdrop/src/delivery.rs) cover concurrent reservations, stale allowances, retries and interrupted spending. Local state and its keys must remain protected. |
| Resuming a delivery | A status response guides the order of work. It cannot authenticate the sender's current bytes. Saved files still need a digest or a prefix proof under [§9.4](../protocol/peerdrop-v2.md#94-deliveries-and-retries). A missing answer cannot authorize another copy. [Digest tests](../../crates/peerdrop/src/v2/outboards.rs) include a rewrite preserving length and modification time. |
| Route restrictions | A reused command ID keeps the stored route. A conflicting restriction is refused before sending. Offline nodes skip public DNS fallback and router port mapping. `--local` can dial a public IP in a link. Use [`local_only` on both ends](../commands.md#stay-on-this-network) for a LAN restriction and review its platform limitations. |
| Local discovery | A new listener first sees the [current passive announcements](../../crates/peerdrop/src/mdns/mod.rs), including those that arrived before it subscribed. Synthetic tests cover 32 peers, a 20-event live queue, duplicate announcements, expiry and explicit lookups. Discovery is a hint. An authenticated connection and the recipient's normal consent rules still apply. |
| Agent commands | [Recovery advice](../commands.md#give-it-to-an-ai-agent) separates a fixed action from a delivery ID. Code can use an argument list and stop before allowing a duplicate. No shell parsing of display text is necessary. |
| Reusing a connection | [`keep_outbound`](../../crates/peerdrop/src/v2/client.rs) needs negotiated `multi_transfer`. No inbox or host is attached. The [reverse-direction test](../../crates/peerdrop/tests/v2_persistent.rs) checks that the peer cannot initiate a file delivery. Delivery checks and grants keep their ordinary authorization rules. |
| Integrity and storage | Receivers still check the trailer, size, root and range lengths before reporting success. Partial writes must make progress or fail. A file counts as saved only after publication and the storage checks. See the [tree](../../crates/peerdrop/src/v2/tree.rs), [part writer](../../crates/peerdrop/src/parts.rs) and [Python peer](../../interop/python/peerdrop_py/rules.py). |

## What remains exposed

- A link containing a token grants access. Keep it out of model input, arguments
  containing literal secrets, logs and support reports. Pass a protected file
  by name. Treat names and received documents as untrusted data.
- Each file has its own compression context and a bounded decoder. Encrypted
  lengths can still reveal compression ratios. Avoid compression when a file
  mixes secrets with content controlled by someone else. A sender can infer
  whether a receiver still has its earlier bytes from range requests. Both
  [compression](../benchmarks/compression.md) and [reuse](../benchmarks/content-reuse.md)
  are off by default.
- On a browser the relay sees traffic timing and volume. Browsers using this
  transport reject a direct-only request. A fast relay test on one machine
  does not establish performance or privacy on a public network.
- Keep the existing authenticated handshake. A faster connection for repeated
  jobs uses an already authenticated session. File writes and grant spending
  are unsuitable for replayable early data without further safeguards
  ([RFC 9001 §9.2](https://www.rfc-editor.org/rfc/rfc9001.html#section-9.2)).
- No new wire format or cryptographic primitive was introduced. Spoken codes
  and pairing remain experimental. This review did not audit their
  cryptography, iroh, the device OS, relay operation or filesystem drivers.

## Compatibility checks

On Windows, `python scripts/check.py --force` finished with `PASSED` in
700 seconds. The final run passed 443 Rust tests including the three
busy-receiver cases, 1,766 Python tests, 88 live v2 exchanges and 55
browser tests. Four Python tests needed Unix filesystem behavior. Nine
WebKit cases required durable storage unavailable in that test environment.
The separate v1 run passed 51 exchanges.

We ran the [kit](../protocol/conformance.md) against this working tree on
Windows. The counts below refer to automated cases. Unsupported cases
could not run with that peer and adapter. The kit also lists checks
that require manual evidence. The [published reports](../protocol/compatibility/README.md)
apply to their own recorded revisions.

| Peer | Passed | Failed | Unsupported | Manual checklist |
| --- | ---: | ---: | ---: | ---: |
| CLI, development build | 782 | 0 | 0 | 12 |
| CLI, optimized build | 782 | 0 | 0 | 12 |
| Python | 782 | 0 | 0 | 12 |
| Chromium with durable storage | 635 | 0 | 138 | 10 |
| Chromium handing files to downloads | 578 | 0 | 195 | 10 |
| Firefox with durable storage, sample | 89 | 0 | 0 | Outside sample |
| Firefox handing files to downloads, sample | 8 | 0 | 0 | Outside sample |

Both CLI runs used the same cases. The CLI adapter exercised real commands for selecting items, leaving out
labels and sending ranges on a first attempt. It no longer edits a private
transfer record to obtain a range-enabled retry. These checks do not
establish full browser conformance or replace device and route trials.

## Where files actually moved

| Environment | Evidence on changes based on `452775e` |
| --- | --- |
| Windows 11 to Linux | [288 direct transfers](../benchmarks/transfer-performance.md#direct-lan) over Wi-Fi and wired Ethernet. The independent Python 3.14.4 receiver at the base revision verified all files byte for byte. |
| Windows 11 | The CLI and Python passed 51 local v1 exchanges and 88 v2 exchanges. A separate [agent trial](../protocol/agent-trials.md#local-cli-trial-2026-12-18) covered seven tasks with a packaged CLI. |
| Linux on WSL | The Python suite passed 1,767 tests, with three skips. This run used a temporary environment. It did not run a native Linux build of the Rust CLI. |
| Windows and Android | [The Pixel emulator](../benchmarks/android.md#emulator-round-trip) fetched 8 MiB and sent it back directly. Signed x86-64 and ARM64 test packages passed 16 KiB alignment checks. Only x86-64 ran. The CLI also passed `cargo ndk check` for 32-bit ARMv7 and x86, targeting API 28. There is a remaining standalone Java context warning. |
| Two browser profiles | [Six page-to-page transfers](../../interop/python/browser/test_browser.py) through a local encrypted relay on Windows with Playwright Chromium 159, Firefox 159 and WebKit 27.2. Chromium exchanged a 1 MiB plus 17 byte file both ways with each engine. The receiver verified the bytes and each sender reported the correct storage outcome. |

The Windows discovery tests exposed an intermittent missed peer. We also
reproduced a gap between a passive announcement and a later subscription
using an in-memory test. The updated subscriber passed this test and four
rounds of four live discovery checks. Packet loss and multicast restrictions
can still prevent discovery. The [command guide](../commands.md) describes
how to connect by link.

These trials did not cover native macOS, iOS, Safari, a physical Android
phone on this revision or a public WAN. Browsers still require a relay.
The [platform guide](../bindings.md) describes the integration choices.

## Dependency checks

`cargo deny check advisories` and `pip-audit` on the frozen Python requirements
reported no known vulnerabilities in the packages checked on this date.
These tools check published advisories. They cannot establish absence of
defects in source, native components embedded in wheels or deployment settings.
Follow the [private reporting process](../../SECURITY.md) for new findings.
