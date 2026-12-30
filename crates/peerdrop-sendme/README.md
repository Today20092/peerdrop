# peerdrop-sendme

Receive from [sendme](https://github.com/n0-computer/sendme) in an app that uses `peerdrop`: the same
`Accepted`, `Destination`, `Cancel` and `Events`. It keeps
[the rules for an adapter crate](https://github.com/Today20092/peerdrop/blob/main/docs/bindings/adapter-crates.md).

```rust,ignore
let ticket: Ticket = pasted.parse()?;
// Direct connections only. To allow a relay, name it: `ticket.relays()` lists the ticket's.
let incoming = peerdrop_sendme::receive(&endpoint, &ticket, &[], cancel).await?;
show(incoming.files()); // names, and sizes that are already proven
let report = incoming.accept(accepted).await;
```

- A ticket is a secret while its sender runs: whoever has it can fetch the files.
- Each piece is checked, then written straight to the destination. A receive needs room for the files once.
- An app can take only some of the files. The others are not fetched.
- sendme tells its sender nothing about what was saved.

It received from the unmodified sendme 0.37.3
[between two Windows computers](https://github.com/Today20092/peerdrop/blob/main/docs/protocol/compatibility/bridges.md#the-sendme-crate-and-the-command)
that met over a relay and then connected directly. It is **not yet tested** with files that go over a relay, or on other systems. It does not send, resume or
run in browsers.

**No person outside the project has reviewed its security**, only AI models. See
[the security policy](https://github.com/Today20092/peerdrop/blob/main/SECURITY.md).

Try it from a checkout of the repository: `cargo run -p peerdrop-sendme --example receive -- FOLDER`, then paste the ticket.
