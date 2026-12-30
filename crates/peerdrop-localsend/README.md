# peerdrop-localsend

Exchange files with the [LocalSend](https://localsend.org) app (protocol v2.1) from a Rust app
that uses [`peerdrop`](../peerdrop): the same sources, destinations, cancel button and progress
events. [Tested with the LocalSend 1.19.1 command line
program](../../docs/protocol/compatibility/bridges.md#the-localsend-crate-and-the-command), **not yet with
its phone or desktop app**.

An app implements `Host` (its profile, the addresses to announce on, consent and results), makes
an `Identity` once and stores it with its secrets, then:

```rust,ignore
let localsend = LocalSend::new(Identity::from_der(certificate, private_key)?);
tokio::spawn({
    let localsend = localsend.clone();
    async move { localsend.run(host, stop).await }
});
let report = localsend.send(&me, &seen.peer, pin, items, cancel, events).await;
```

For a PIN, the receiving app returns it from `Host::pin`, and the sending app passes it to `send`
after `Error::PinRequired`. A PIN tells the receiver that the sender knows it. It does not prove to
the sender who the receiver is: that device reads what was typed. What is not supported is listed in
the crate's documentation (`cargo doc -p peerdrop-localsend --open`). The rules the crate keeps: [write or use an adapter crate](../../docs/bindings/adapter-crates.md).

The crate is not published yet.
