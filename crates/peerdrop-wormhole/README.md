# peerdrop-wormhole

Exchange files with [Magic Wormhole](https://github.com/magic-wormhole/magic-wormhole) programs
from an app that uses `peerdrop`: the same `Outgoing` items, `Destination`, `Cancel` and `Events`.
It keeps [the rules for an adapter crate](https://github.com/Today20092/peerdrop/blob/main/docs/bindings/adapter-crates.md).

It exchanged files and folders with the Python program 0.25.0, and a file each way with
wormhole-william 1.0.8, [on one Windows computer](https://github.com/Today20092/peerdrop/blob/main/docs/protocol/compatibility/wormhole.md#the-rust-crate).
It is **not yet tested** with other Magic Wormhole programs, between two computers or on other
systems.

**No person outside the project has reviewed its security**, only AI models. See
[the security policy](https://github.com/Today20092/peerdrop/blob/main/SECURITY.md).

```rust,ignore
// Send: show the code, then wait for someone to type it.
let pending = peerdrop_wormhole::allocate(items, Options::default(), cancel).await?;
show(pending.code.expose());
let report = pending.send(events).await;

// Receive: a folder also needs a private staging folder, with its limits.
// An app with a store of its own can use Staging::in_destination, which needs the room only once.
let code = peerdrop_wormhole::parse_code(typed).ok_or(NotACode)??;
let incoming = peerdrop_wormhole::receive(code, Options::default(), cancel).await?;
let staging = Staging::new(private_folder, max_bytes, max_files);
let report = incoming.accept(accepted, Some(staging)).await;
```

It does not do text messages, Dilation, resuming, receiving a code by sending, or browsers. The
[crate documentation](https://docs.rs/peerdrop-wormhole) says more.
