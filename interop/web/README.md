# PeerDrop in a web page

- [`receive.html`](receive.html) opens a PeerDrop link in the app that the person has ([§10.1](../../docs/protocol/peerdrop-v2.md)).
- [`peer/`](peer) is a peer of its own: it receives and sends files in the browser. Its engine is the Rust library, built for the web by [`crates/peerdrop-web`](../../crates/peerdrop-web).

## Try the peer

It needs Rust's `wasm32-unknown-unknown` target, and a clang that builds for it. On Windows, put `C:\Program Files\LLVM\bin` in the `PATH`.

```sh
export CC_wasm32_unknown_unknown=clang AR_wasm32_unknown_unknown=llvm-ar
cargo build -p peerdrop-web --target wasm32-unknown-unknown --release
cargo run -p peerdrop-web --example web -- bundle target/wasm32-unknown-unknown/release/peerdrop_web.wasm target/web
python -m http.server --directory target/web 8000
```

Open `http://localhost:8000`. Elsewhere than on `localhost`, the page needs HTTPS. It uses n0's public relays. The settings in the address, such as `?relay=URL`, are only for tests: the page reads them only when the test harness (`peerdrop_kit/browser.py`) switched test mode on.

## Open an invitation

Use a page whose operator you trust with the files and the full invitation.
Paste a receiver link to send, or paste a share link and select **Review files**.
A QR reader can also open this page with the whole v2 link percent-encoded
once after `#` ([§10.1](../../docs/protocol/peerdrop-v2.md#101-links)).
The first script removes the fragment, including on later changes in the
same tab. It holds one invitation in memory until it is used or replaced.
The page checks it locally. **Use this receiver** fills the send form.
**Review shared files** requests the list. Neither accepts files. Compare
the fingerprint with the sender, review the sizes, then choose **Receive**
or **Decline**. Only displayed, checked items are selected. The button
shows a partial selection before consent, and the result counts skipped files.
**Cancel** stops a pending request. An interrupted fetch keeps its link in
that tab for **Try again**, which requests a fresh review. Check existing
downloads first. A changed delivery stops for review. For an incoming
transfer, ask the sender to start again.

The encrypted v2 connection authenticates the peer key in the link.
It cannot vouch for a person's name or a page modified by its operator.
The referring app, extensions and history sync may have seen the link.
Serve the bundle from a dedicated HTTPS origin. Keep its restrictive CSP,
set `Content-Security-Policy: frame-ancestors 'none'` as an HTTP header,
and add no other scripts, assets or analytics. Never put a link in the
query or in logs. Relays carry encrypted traffic and observe connection
metadata. This page cannot honor a direct-only or local-only route.

## Handling offers in another app

Use the `question` from an `asked` event to answer that offer. Remove the
prompt on `gone`. Treat `operation` as an opaque local handle for progress,
pause and cancel on incoming transfers. Two authenticated senders may use
the same `delivery` ID. Retire the control on `received` or `interrupted`.
For outgoing sends the control takes the delivery ID you supplied.
For `fetch`, supply a fresh operation ID. The sender owns the delivery ID.
Retire the operation on `received` or `fetch_failed`, even after a `gone`
that dismisses a pending question. Treat `changed` as a stop.
Always check the individual item results before reporting success.

## What it keeps

| | With storage | Without |
| --- | --- | --- |
| When | The browser lets a worker write files in its private file system (OPFS). The page tries it at each start | Some private windows, and old browsers |
| Files go to | The page, which shows them with a button to download them | The browser's downloads |
| It tells the sender | `saved` | `received`, because it cannot see whether the download ends well |
| It announces | `pause` and `bao_ranges` too | Neither |
| After a reload | The same peer. Only what is missing or damaged comes again | The same peer in this tab. A file starts again from its beginning |
| A damaged file | Only its damaged parts come again | The browser shows a failed download |

In both, the page never has a whole file in memory. If a disk is slower than the network, Chromium also makes the sender of a download wait. Firefox and WebKit do not: they take what comes and hold it themselves. Unfinished files of the last seven days are kept. Chromium and Firefox count the holes of such a file as used, so a resumed file needs room only for what it still grows by. Only one tab at a time can be the peer. A browser can delete the storage of a page, so the page asks it not to, and starts again as a new peer if that happens.

**`saved` in a private window.** Chromium gives a private window OPFS too, and deletes it when the window closes. The page cannot tell such a window from a normal one, so it says `saved` there as well. It does not wait for the browser to promise to keep the files (`navigator.storage.persist()`): Chromium promises that only to sites that a person uses often, so most normal windows would lose `saved` and the recovery that goes with it. When the browser does not promise, the page tells the person that the files may go, and to download the ones they want to keep.

Each question shows where the files go and what a stopped transfer costs, above its buttons and before the person decides.

**Limits.** A sender that loses its connection has to send again. The page gives files it sends no digest, so their receiver starts an unfinished file from the beginning. Resuming a fetch requires private storage and a share that still matches. A download handoff cannot promise recovery. Clearing site data loses the private files and delivery records.

## Optional browser modes under study

**Installed share target.** The [browser experiment](../python/browser/test_browser.py)
builds a multipart POST locally, reads the two file fields and puts them in
the ordinary picker. It ignores recipient text, clears the previous recipient,
checks that clearing the files cancels the selection, and sends only after
the person chooses a receiver and presses Send. The bytes stay in the browser
until then. The page registers no share target. Before advertising one, test
installation and OS sharing, enforce a body limit before decoding, and
verify that a missing service worker cannot upload the files to the host.
The picker and QR link above work without installation.

**Offline LAN proposal, disabled.** Plain HTTP reveals filenames, contents
and any authorization to the network. A bystander could change them. A
fragment cannot protect those bytes. Never fall back to this mode from
PeerDrop. Require an explicit choice of the separate protocol and direction,
an allowed local route, a warning at both ends and confirmation on the host.
A QR would carry only the selected interface's local landing address. No
grant, PIN or reusable secret belongs in a path, query, log or diagnostic.

Before enabling it, review authorization and local network assumptions.
Proposed limits for either direction are one confirmed operation, one stream
at a time, 10 files and 100 MiB total, with a five-minute deadline. Restrict
reads to selected files and writes to one selected root. Count actual bytes,
quarantine partials, refuse collisions and publish only completed files.
Test cancellation, expiry, refusal and loss of the interface. Each must
close the listener and delete partials. Require CLI JSON, the page and the
skill to identify plain HTTP, no peer authentication, no encryption and no
durable receipt before any implementation can ship.

## Test it

`test_two_browser_profiles_exchange_a_file_in_both_directions` runs the web
page at both ends of a local encrypted relay. Each profile has a separate
identity. Chromium exchanges a file with a second Chromium profile, Firefox
and WebKit. The test checks the bytes at each destination and the receipt
seen by each sender. A browser download counts as `received`. Only durable
storage can report `saved`.

The Firefox kit checks a file that grows between the offer and the answer.
Firefox can leave `File.size` unchanged and clip every slice at that old
size. Reading `File.stream()` lets the sender check for an extra byte.
An edit that keeps the same length can still go unnoticed. For restart
checks the adapter ends the Firefox worker before the other peer hangs up.

`python scripts/check.py` builds the page and runs `interop/python/browser` in Chromium, and also in Firefox and WebKit if Playwright has them (`uv run playwright install firefox webkit` in `interop/python`). Nobody has tried it in Safari itself or on a phone yet. [The kit](../../docs/protocol/conformance.md#check-a-version-2-peer) checks it as `browser-peer`.
