# peerdrop-localsend

Exchange files with the [LocalSend](https://localsend.org) app (protocol v2.1) from a Rust app
that uses [`peerdrop`](https://crates.io/crates/peerdrop): the same sources, destinations, cancel button and progress
events. [Tested with the LocalSend 1.19.1 command line
program](https://github.com/Today20092/peerdrop/blob/main/docs/protocol/compatibility/bridges.md#the-localsend-crate-and-the-command), **not yet with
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
the sender who the receiver is: that device reads what was typed. When the person hides the device,
`stop` ends a running receive, and `set_open(false)` lets it finish first. What is not supported is listed in
the [crate's documentation](https://docs.rs/peerdrop-localsend). The rules the crate keeps: [write or use an adapter crate](https://github.com/Today20092/peerdrop/blob/main/docs/bindings/adapter-crates.md).

**No person outside the project has reviewed its security**, only AI models. See
[the security policy](https://github.com/Today20092/peerdrop/blob/main/SECURITY.md).
