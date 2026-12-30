# Should PeerDrop have a standalone browser WebRTC binding?

**Recommendation for [#166](https://github.com/Today20092/peerdrop/issues/166): wait.** Keep the
experiment [`rtc`](rtc-binding.md) as it is, off by default. Do not write a Rust peer for it or offer
it to users yet. First run [one test with two real devices](#the-smallest-test-that-could-prove-this-wrong).

1. **The gain is real only on one network, and it is not measured.** The binding uses no STUN or TURN
   server, so it cannot be expected to connect two homes. It has never run between two devices.
2. **A better relay fixes most of the slowness**, on every network, with no new cryptography. The page can
   use one today only when [the link that it opens names it](#what-a-person-gains-and-loses).
3. **iroh wants WebRTC as a transport of its own.** That would give the page we already have a direct
   path, and would leave a second binding with little to add.

This is a source review by an AI model (Claude Opus 5.6) from 29 December 2026, at `d05f8ff`. Nothing
was built or run for it, and it changes no rule or code. The maintainer decides.

## Three things with similar names

| | What it is | State |
| --- | --- | --- |
| [Web page](../../../interop/web/README.md) | The Rust library as WebAssembly. Everything goes through a relay | Shipped |
| [`x-webrtc`](x-webrtc.md) | An upgrade. Control stays on the relayed QUIC session, and file bytes move to WebRTC | Draft, not built |
| [`rtc`](rtc-binding.md) | **Standalone, the subject here.** Plain JavaScript, one WebRTC data channel for everything, no iroh and no relay | Built as an experiment in [#251](https://github.com/Today20092/peerdrop/pull/251): a page and the Python peer. The Rust library and the command cannot speak it |

The [study of 26 December](standalone-browser-study.md) asked if this can work at all. The experiment
answered yes, on one PC. This page asks if it is worth finishing.

## What a person gains, and loses

| | Page today, over a relay | `rtc` as built |
| --- | --- | --- |
| Two devices on one Wi-Fi | File bytes leave the network and come back, unless the relay is there too | Bytes stay on the network |
| Two devices in different places | Works | Not expected to work without a STUN server, except where one device has a reachable address. Not tried |
| Speed on one PC, other networks aside | [5.9 to 6.3 MB/s received](../../benchmarks/browser-direct.md) | [5.9 to 6.7 MB/s with Python, 10 MB/s page to page](rtc-binding.md#6-try-it). A different setup, so no comparison |
| Speed over the free public relay | [0.12 MB/s. 64 MiB did not finish in 10 minutes](../../benchmarks/relay.md#results) | Does not apply |
| Speed over a home relay | [1.9 MB/s with the default limit, 8.2 to 8.7 MB/s without a limit](../../benchmarks/relay.md#results) | Does not apply |
| Page to load | About 2.5 MB compressed | About 22 KB compressed |
| Who sees the addresses and the timing | The relay | Whoever carries the two codes, and the other device |
| A transfer that was cut | Goes on, where the browser has storage | Starts again |
| Largest delivery | Not held in memory | 512 MiB. The browser holds all of it until the end |
| Best result it can report | `saved` | `received` |
| Peers it can reach | Every full peer, such as the command | Another such page, and the Python test peer |

**For scale:** 1 GB takes about 2 hours 20 minutes at 0.12 MB/s, 9 minutes at 1.9 MB/s and
3 minutes at 6 MB/s. This is arithmetic from the speeds above, not a measurement.

The [decision for #18](../../benchmarks/browser-direct.md) says that the relay is not what is slow.
That was true on loopback. The relay runs show that the free public relay is far slower than the page.
iroh calls these relays [suitable for development and hobby use only](https://docs.iroh.computer/iroh-services/relays/public)
(read 29 December 2026). But a relay with the command's default limit is already 16 times faster. It
also works between two homes, and it needs no new protocol.

**Two parts are not finished.** The page can use such a relay when it opens a link that names it. In the command,
the way to make such a link with the usual route policy is [still an experiment](../../commands.md#run-a-relay-for-others).
The page's own link always names a public relay, because its setting for another one is
[only for tests](../../../interop/web/README.md#try-the-peer). So whoever sends to that link gets the slow relay.

## What it costs

**Code that exists.** 1,597 lines of JavaScript and 537 of Python, and 579 lines of tests. It has
no build step and no dependency in the page.

**Code that is missing:**

| Part | Why | Size |
| --- | --- | --- |
| A Rust peer | Without it, no PeerDrop app can talk to the page | The [stream layer](../../../crates/peerdrop/src/mux.rs) of `lan-tcp` can be used again. `lan-quic` took about 500 lines for its own part. A WebRTC library is a new dependency |
| Addresses in Rust | [`str0m`](https://github.com/algesten/str0m#nic-enumeration-and-turn-and-stun) leaves finding the device's addresses to the program. A browser hides its own behind a `.local` name, so the program may have to look that up too | Not known |
| A way to carry two codes | See [the server question](#does-it-still-need-a-server) | The largest part, and a security surface of its own |
| Storage and recovery in the page | Without it, a person loses what the page of today does | The page of today has it in Rust, so it would be written again in JavaScript |
| Test data for the codes, and a place in CI for the scenarios | [#166 asks for vectors](https://github.com/Today20092/peerdrop/issues/166) | Small |

**Libraries.** `str0m` 0.26.0 (22 November 2026) does no input or output itself. `webrtc` 0.21.5 has a
0.22 in alpha since 24 December 2026. Neither has reached 1.0. The Python peer uses `aiortc` 1.18.0
(21 December 2026). Dates are from [crates.io](https://crates.io/crates/str0m) and
[PyPI](https://pypi.org/project/aiortc/).

**Page size.** The scripts and the HTML of `interop/rtc` are 62,358 bytes, or 22,137 when each is compressed with
gzip -9. The WebAssembly file of today's page was [2,483,680 bytes](../../benchmarks/browser-direct.md)
compressed on 15 December. The small page does less, so part of the difference is missing features.

**Security review.** `rtc` adds a signature format, a parser for untrusted codes and a second way to
prove an identity. The [reviews of 27 December](../../audits/2026-12-27-ai-security-reviews.md) do not
mention it. [The rule](../../extensions.md#promote-it) asks for reviews by several AI models from
different companies before it can turn on by default. A signaling service needs its own review.

## Which browsers

The page needs Ed25519 keys and `Uint8Array.fromHex` and `toBase64` in the browser. From these, the
oldest versions are worked out below, not tested. Source: MDN's
[browser data 8.1.14](https://www.npmjs.com/package/@mdn/browser-compat-data), 17 December 2026.

| Browser | Oldest version by its features | Tried with `rtc` |
| --- | --- | --- |
| Chrome, desktop and Android | 140 | Chromium 161 on a PC, both directions. Android not tried |
| Firefox, desktop and Android | 133 | Firefox 162 on a PC, with the Python peer. Android not tried |
| Safari, Mac and iPhone | 18.2 | **Not tried.** WebKit on Linux [found no address](standalone-browser-study.md#isolated-browser-measurements) in the earlier study, on loopback only |

**Prompts are coming.** They can turn "open the page" into "open the page and allow access".

- **Chrome** asks before a public site may reach the local network, [since version 142](https://chromestatus.com/feature/5152728072060928).
  WebRTC is still exempt: the check is in the code and
  [off by default](https://github.com/chromium/chromium/blob/30e041d8132505a8e9799c893c50578c183048be/services/network/public/cpp/features.cc#L189-L195)
  (29 December 2026). Chrome can switch such a check on without a new version. It has said that it [plans to include WebRTC](https://developer.chrome.com/blog/local-network-access),
  and a [way for sites to opt out for a time](https://github.com/chromium/chromium/blob/30e041d8132505a8e9799c893c50578c183048be/third_party/blink/renderer/platform/runtime_enabled_features.json5#L4791-L4799)
  is in the code too. No version is named.
- **macOS 26** can show its own local network prompt for any page that uses WebRTC without the camera
  or microphone, according to [a report to the WebRTC group](https://github.com/w3c/webrtc-pc/issues/3109)
  (18 May 2026, open).
- **Firefox** has the same kind of check [on by default](https://github.com/mozilla-firefox/firefox/blob/8afc9fca075bc49997797979259f4752d5fb6672/modules/libpref/init/StaticPrefList.yaml#L16506-L16510)
  in its source (29 December 2026). We did not find out if it covers WebRTC.

**Names instead of addresses.** Without the camera or microphone, browsers show a random `.local` name
in place of the device's address. The other device finds it by mDNS. Networks that block mDNS break
this. The [draft that describes it](https://datatracker.ietf.org/doc/html/draft-ietf-mmusic-mdns-ice-candidates-03#section-5.1)
says so. It is from December 2021, and it expired without becoming a standard.

## What must be signed, and by whom

WebRTC encrypts by itself, but it does not know who the other side is. The certificates are made fresh,
and their fingerprints are only as good as the channel that carried them
([RFC 8827](https://www.rfc-editor.org/rfc/rfc8827), January 2021).

| What | Who signs or proves it | Who checks it |
| --- | --- | --- |
| Offer: fingerprint, ICE values, addresses, both `peer_id`s | The initiator, with its Ed25519 key | The acceptor, before it gives anything to WebRTC |
| Answer: the same, and the hash of that one offer | The acceptor, with its Ed25519 key | The initiator, which must know this `peer_id` before it starts |
| The certificate belongs to this connection | Each device, in the DTLS handshake | The other device's WebRTC library, against the signed fingerprint |
| Tokens, offers and receipts | As over iroh | As over iroh. A connection grants nothing |
| The page itself | **Nobody.** Whoever serves the page can change all of the above | The person, by where they open it |

The browser's key belongs to the site that made it. Another address of the same page is another peer.
Whoever carries the codes signs nothing and needs no trust for identity. They can still read the
addresses, delay the codes or drop them.

**The design looks sound on reading**, and the tests refuse a changed code, a replayed one and an
answer to another offer. That is no review. A reviewer should start with these:

1. **An answer is given before consent.** The Python peer
   [answers every valid offer](../../../interop/python/peerdrop_py/bindings/rtc.py) that names it. The
   answer holds its real addresses. The [study](standalone-browser-study.md#standalone-experiment-for-review)
   asked for consent first. On one PC this is harmless. With a signaling service, a stranger who knows
   the `peer_id` could collect addresses.
2. **A code has no end date in it.** Freshness rests on a new certificate for each code and a wait of
   60 seconds. A service that stores codes needs a rule of its own.
3. **The same key signs codes and TLS handshakes**, each with another start.
   [The draft](rtc-binding.md#7-for-a-reviewer) asks if that is enough.

## Does it still need a server?

Yes, for some of it. "No relay" does not mean "no server".

| Job | Needed? | Today |
| --- | --- | --- |
| Give the page to the browser | **Always.** It needs `https://`, or `http://localhost`. A phone cannot open a page from a PC on the same Wi-Fi without a certificate that it trusts | The test program serves `localhost` only |
| Carry the offer and the answer | **Always something.** Two codes, one each way | The test program does it. Nothing exists for two devices |
| Find a public address (STUN) | For most connections between two networks | Left out on purpose |
| Forward bytes when no direct way exists (TURN) | For some networks | Forbidden. It would be a relay again |

**Carrying the codes is the hard part.** We counted 645 to 1,150 characters for a code with one to four
addresses. That fits in a QR code, but both devices then need a camera or a way to copy text. If the
carrier is missing, the attempt ends, and nothing else is tried in silence. The
[volunteer ring of #187](rendezvous-review.md) is the planned carrier, and it is not built.

Other projects have the same need. [LocalSend's draft](https://github.com/localsend/protocol/blob/main/v3/webrtc-diagram.mermaid)
(27 July 2026) and [PairDrop](https://github.com/schlagmichdoch/PairDrop/blob/master/docs/technical-documentation.md)
exchange them over a server. [FilePizza](https://github.com/kern/filepizza#readme) can also run a TURN server.

**Route policies.** Only `auto` can work, as [the draft says](rtc-binding.md#4-route-policies). A page
must refuse the others before it gathers addresses.

| Policy | Why a page cannot promise it |
| --- | --- |
| `direct_only`, `private_only` | The other side could use its own TURN server, and the browser would not show it |
| `local_only` | A page cannot tell which networks its device is on. The [WebRTC API](https://www.w3.org/TR/webrtc/#rtcicetransportpolicy-enum) (13 March 2025) knows only `all` and `relay` |

## Other ways to the same goal

| Way | One Wi-Fi | Two networks | New cryptography here | State on 29 December 2026 |
| --- | --- | --- | --- | --- |
| **A better relay** for the page | Faster, but the bytes still leave the network | Yes | None | Works today with [`peerdrop relay run`](../../benchmarks/relay.md) and a domain name, for [links that name the relay](#what-a-person-gains-and-loses). Not yet tried from a page on an `https://` site |
| **WebRTC inside iroh** | Yes | Yes, if done fully | None expected: QUIC would still prove both keys inside | iroh [wants it](https://github.com/n0-computer/iroh/discussions/4024) and named May to July 2026 as the earliest time. Release [1.7.0](https://github.com/n0-computer/iroh/releases/tag/v1.7.0) (10 December) does not list it. [An outside attempt](https://github.com/anchalshivank/iroh-webrtc-transport) works by its author's account, with no commit since 10 May. The interface it needs is [experimental](https://docs.iroh.computer/transports/bluetooth) |
| **WebTransport** to a program | Yes, page to program only | Only to a reachable address | A binding for the browser's key | [In all three engines](https://developer.mozilla.org/en-US/docs/Web/API/WebTransport/WebTransport#browser_compatibility) since Safari 26.4. [The certificate may live two weeks at most](https://www.w3.org/TR/webtransport/#certificate-hashes) (30 July 2026). Chrome [asks the person](https://chromestatus.com/feature/5126430912544768) for a local address since 147 |
| **`rtc`**, this binding | Yes | Not without STUN | Signed codes | Experiment |

**WebTransport deserves a look if direct browser access is wanted.** A program could put its address and
the hash of its certificate in one link or QR code. No code has to go back. It is QUIC, so streams and
flow control exist already. It cannot connect two browsers.

WebRTC can also do without the way back when it dials a reachable program. [libp2p does this](https://github.com/libp2p/specs/blob/master/webrtc/webrtc-direct.md)
(revision of 20 June 2026). It had to change its first method, because Chromium is closing the trick
behind it. `rtc` does not use that trick.

## The smallest test that could prove this wrong

One Wi-Fi is the best case for this binding: no STUN is needed, and the bytes have the shortest way. If it
does not win there, the binding as built has no case. The test needs **no new protocol code**, only a person with an
iPhone, an Android phone and a PC.

1. Start `rtc.py` on the PC. Serve its page under an `https://` name with a certificate that the phones
   trust, as [the draft describes](rtc-binding.md#6-try-it). Turn off any VPN.
2. **Connect** ten times each from Safari on the iPhone and Chrome on the Android phone. Write down each
   failure, each prompt and the time until the session is open.
3. **Send 64 MiB** five times each way. Measure from the tap until the receipt.
4. Do step 3 with today's page and the same phones, through a home relay with its default limit, then
   without limits (`--device-rate none --total-rate none`), and once through the public relay. The page
   must open a link from the PC that [names the relay](../../commands.md#run-a-relay-for-others).
5. Switch the phones to mobile data and connect ten times. The page's address must be reachable from the
   internet for this, because the page also sends its codes there. Count only the tries in which both codes
   arrived. We expect failures. Success here would be news.

| Result on one Wi-Fi | Then |
| --- | --- |
| Fewer than 9 of 10 connections in either browser | **Skip.** People would need the relay anyway |
| Less than twice as fast as the page through the home relay with its default limit | **Skip.** It does not pay for a second protocol path |
| Both limits passed | Go on to the conditions below |

These limits are a proposal, set before any measurement. The second one means about 4 MB/s, and `aiortc`
reached 6 to 7 MB/s on one PC. The relay's default limit is a setting. Without it the page got
8.2 to 8.7 MB/s, so compare with that speed too before you build anything.

## Where the acceptance list of #166 stands

| Criterion | State |
| --- | --- |
| Draft with an identifier, bootstrap, signaling, consent, metadata and identity | **Mostly.** The [draft](rtc-binding.md) and the [study](standalone-browser-study.md) cover it. Discovery and carrying the codes are left to the app, and consent before an answer is open. `x-webrtc` is unchanged |
| Ordered channels, stream numbers, end, reset, limits, backpressure. Measure plain JavaScript | **Defined and built.** One channel carries all streams, with the numbers of `lan-tcp`. Size is measured above. Peak memory is not |
| Policy by browser, refusal before dialing, no TURN, separate review | **Documented.** Safari and phones are open. The review has not happened |
| Schema and vectors, two implementations, both pairings | **Partly.** Page to page and page to Python work. The [study's vectors](../../../interop/studies/channel-cases.json) describe channel decisions. The codes are tested in [`test_rtc.py`](../../../interop/python/tests/test_rtc.py) and have no published vectors |
| Real LAN, WAN, NAT, startup, throughput and memory against the page | **Not done.** The test above is the first step |
| A published decision | **This page proposes one: wait** |

[#34](https://github.com/Today20092/peerdrop/issues/34) is closed, but it measured no browser. A phone and
a PC on two networks [found no way in 6 of 6 tries](../../benchmarks/real-network.md#a-phone-on-mobile-data)
without a relay to help. That was iroh and not WebRTC, but the same routers would stand between them.

## What would change the answer

**Recommendation: wait.**

- **Build it** if all of these hold: the test passes, a way to carry the codes is built and reviewed, and
  a real app asks for a page that cannot load iroh. Then write the Rust peer first.
- **Skip it** if the test fails, or if iroh ships WebRTC for browsers. Then retire `rtc` by
  [the usual steps](../../extensions.md#retire-it) and let the page use iroh's path.
- **Look at WebTransport first** if the wish turns out to be "my phone's browser to my PC on one Wi-Fi".
- **Do not wait for ever.** If nobody has run the test by the end of June 2027, treat that as no demand
  and skip it.

Until then, the best thing for people who use the page is a relay that is faster than the public one.

## Not verified

- No browser, phone or network was tried for this page. Every speed comes from the linked measurements.
- Safari: that the page runs there, and which addresses it shows without camera access. Its
  [source](https://github.com/WebKit/WebKit/blob/956ade84f0fac485d2ba4d8b60431796b05c59bc/Source/WebCore/Modules/mediastream/PeerConnectionBackend.cpp#L178-L182)
  hides addresses where mDNS works. No Apple page confirms what a person gets in 2026.
- When Chrome will ask for WebRTC, and if Firefox already does. The Chromium ticket and Mozilla's help
  page could not be read by a program.
- How often WebRTC connects between two real networks. We found no recent primary source with numbers.
- What happens on a phone when the screen locks during a transfer.
- The outside iroh transport was read about, not run.
