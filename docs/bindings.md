# Use PeerDrop from another language

For a host driving the command, see the [draft application contract and executable Python example](bindings/application.md).
To try the Rust crate, independent Python wheel or TypeScript client for Node and Bun,
run the [local package checks](bindings/packages.md).

There are two ways: bind the [Rust library](../crates/peerdrop), or write a peer on the iroh bindings of your language. The 2.0 release covers the Rust library and command. Keep your language wrapper in your app and pin the version you test.

| You build | Take |
| --- | --- |
| A script, or an app that may start a program | The [`peerdrop` command](commands.md). It prints JSON, and you need no binding |
| A web page | The Rust library as WebAssembly, with [`wasm-bindgen`](https://wasm-bindgen.github.io/wasm-bindgen/) |
| An Android app, or a desktop app in Kotlin or Swift. iOS is not supported: nobody has tried it | The Rust library through [UniFFI](https://mozilla.github.io/uniffi-rs/) |
| C, C++, or a language without UniFFI bindings | The Rust library behind a C ABI. [cbindgen](https://github.com/mozilla/cbindgen) writes the header |
| Node.js, Python, Kotlin or Swift without any Rust of your own | A peer from the [specification](protocol/peerdrop-v2.md), with the [skill](../skills/implement-peerdrop/SKILL.md), on the [iroh bindings](https://docs.iroh.computer/languages) |

## What to bind

Make the wrapper a crate of its own and give it few, large calls: open a peer, send paths to a link, listen with a folder, answer an offer, cancel, and one stream of events. Files stay on the Rust side: pass paths or handles over the border, not file contents.

Whatever the language, show `saved` only when the report says it (§6.8), and treat links that hold a token as passwords.

For repeated requests, keep the node alive. In Rust, ask
[`Node::warm()`](../crates/peerdrop/src/node.rs) for the open session with the
peer. If there is none, connect, check for the negotiated
`v2::capability::MULTI_TRANSFER` and call `Node::keep_warm()`. It sends,
fetches and checks deliveries without accepting new work from the other end.
The node keeps one session per authenticated peer and
[lets go of it](../crates/peerdrop/README.md#send-several-jobs-to-the-same-peer)
after 60 idle seconds, on another network or after a change to the pairing. For a peer without that
capability, use one session per job. Persist the delivery ID before sending.

To send from or save to something that is not a file, read [sources and storage of your own](bindings/storage.md).

## Browsers

- Build for `wasm32-unknown-unknown`. `Session`, `Server` and `v2` are there. `Node`, `Folder` and finding peers nearby are not: the page makes its own iroh endpoint and implements `Destination` for its storage.
- iroh needs `default-features = false`. There is no npm package of iroh for browsers, so the wrapper is yours ([iroh](https://docs.iroh.computer/languages/wasm-browser)).
- **Every connection from a browser goes through a relay**, encrypted end to end. So a page refuses the policies `direct_only` and `local_only` before it dials (§5).
- Only storage that the page controls counts as `saved`: OPFS, or a File System Access file that closed without an error. A normal download is `received` (§6.8).

In Node.js, Deno and Bun, take the native package [`@number0/iroh`](https://docs.iroh.computer/languages/javascript) and not WebAssembly: it can connect directly.

## Mobile and desktop, with UniFFI

On Android, initialize the JVM and application context **before starting the
first endpoint**. Follow [iroh's Android initialization instructions](https://docs.rs/iroh/1.6.0/iroh/endpoint/struct.Endpoint.html#usage-on-android)
for `iroh::dns::install_android_jni_context`. If the runtime already initializes
`ndk-context`, use that context. The system DNS resolver and network interface
discovery can both need it. A standalone child process cannot inherit a
Java context from the activity. See the [Android trial](benchmarks/android.md#emulator-round-trip)
for the difference.

- UniFFI itself makes Kotlin, Swift, Python and Ruby. Others, such as C#, Go, Dart and Java, are [separate projects](https://github.com/mozilla/uniffi-rs#third-party-foreign-language-bindings), each with its own pace.
- Build the wrapper as `cdylib`, and also as `staticlib` for iOS ([UniFFI](https://mozilla.github.io/uniffi-rs/latest/tutorial/Prerequisites.html)).
- Generated `async` calls run on the runtime of the app, but PeerDrop needs [Tokio](https://tokio.rs). Keep one Tokio runtime in the wrapper, `spawn` the work there, and await its handle ([UniFFI on runtimes](https://mozilla.github.io/uniffi-rs/latest/internals/async-overview.html)).
- In Python, an iroh 2.0.0 object is freed on the thread that drops it. The garbage collector can do that while the thread holds a lock that iroh needs, and the program then stops for good. `_freed_later` in [`peer.py`](../interop/python/peerdrop_py/peer.py) prevents it.
- If you write a peer instead: iroh's Swift package has iOS and macOS built in. Its Kotlin package does not cover Android, so you [build that from source](https://docs.iroh.computer/languages/kotlin).

## A C ABI

Use opaque handles with one function that frees each, integer error codes, and a callback or a queue for events. Catch panics at the border. Do not let a Rust type, a Rust string or an allocation cross it without a function of yours that frees it.
