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

## Handling offers in another app

Use the `question` from an `asked` event to answer that offer. Remove the
prompt on `gone`. Treat `operation` as an opaque local handle for progress,
pause and cancel on incoming transfers. Two authenticated senders may use
the same `delivery` ID. Retire the control on `received` or `interrupted`.
For outgoing transfers the control takes the delivery ID you supplied.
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

**Limits.** The page only receives from peers that connect to it. The library can fetch from a link (`Session::fetch`), but the page has no button for it yet. A sender that loses its connection has to send again. It gives the files that it sends no digest, so their receiver goes on only from the beginning of a file that it has a part of.

## Test it

`test_two_browser_profiles_exchange_a_file_in_both_directions` runs the web
page at both ends of a local encrypted relay. Each profile has a separate
identity. Chromium exchanges a file with a second Chromium profile, Firefox
and WebKit. The test checks the bytes at each destination and the receipt
seen by each sender. A browser download counts as `received`. Only durable
storage can report `saved`.

`python scripts/check.py` builds the page and runs `interop/python/browser` in Chromium, and also in Firefox and WebKit if Playwright has them (`uv run playwright install firefox webkit` in `interop/python`). Nobody has tried it in Safari itself or on a phone yet. [The kit](../../docs/protocol/conformance.md#check-a-version-2-peer) checks it as `browser-peer`.
