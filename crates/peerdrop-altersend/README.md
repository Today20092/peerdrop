# peerdrop-altersend

An optional Rust library for exchanging files directly with [AlterSend 2.2.0](https://github.com/denislupookov/altersend/releases/tag/v2.2.0).
**Unreleased.** Use a path dependency on this directory with `peerdrop` 0.3.2.
There is no PeerDrop command for this adapter.

The sender hosts a code. The receiver joins it. These match AlterSend's
`host` / `shareFiles` and `join` / `downloadFiles` roles. One call serves one
peer and one offer. Use a Tokio runtime with I/O and timers enabled.

```rust,ignore
use peerdrop_altersend::{Code, Network, Offer};

let network = Network::default();
let code = Code::generate();
share_privately(code.expose()); // 64 hex characters
let sent = network.send(&code, outgoing, cancel, events).await?;
```

```rust,ignore
let code: Code = pasted.trim().parse()?;
let host = |offer: Offer| async move { // folder and stop are shared references
    let ids = ask_the_person(&offer.items).await?; // Err(DeclineReason) refuses
    let mut yes = Accepted::new(Box::new(folder.delivery("altersend", &offer.id)), stop.token());
    yes.items = Some(ids);
    Ok(yes)
};
let received = Network::default().receive(&code, &host, cancel).await?;
```

The [trial example](examples/altersend_trial.rs) uses both calls. Nothing joins
the network until the app polls one. `Network::bootstrap` replaces the public
HyperDHT entry points. A list of loopback nodes binds locally. Use a new code
each time. Anyone who gets it can take the other side's place. The Noise
connection and version 2 code proof identify no person or paired device.
No person outside the project has reviewed this adapter's security.

## What a result means

- Check both `report.error` and each item. A drive `ack` for that file means
  `SendEnd::Received` at most. Without it, a whole file is `Unconfirmed`.
  A receiver can request individual files, including while another file is
  downloading. The sender serves requests in arrival order, once per file.
  An explicit session end skips the rest. A disconnect or silence can leave
  unrequested files `NotDelivered`.
  **Keep the originals.**
- The sender checks size and any supplied BLAKE3 digest. AlterSend sends no
  content hash. The receiver cannot detect a sender supplying the wrong bytes
  of the right length.
- The host gets the whole checked list before any download request. Show
  untrusted paths with `peerdrop::path::visible`. Leave `Accepted::items` unset
  to take everything. Each file goes straight to the destination. A local
  commit survives a lost receipt, but a failed `finish` overrides all commits.
- Use the whole-transfer cancel button and await the result. A write or commit
  in progress finishes first. Dropping the future closes the connection but
  can skip destination cleanup. No pause, resume or per-file cancellation.

## Limits

- Direct IPv4 over UDP. DHT nodes see addresses and a discovery key. The
  adapter uses them to find the peer and forward handshakes. It never
  configures a file relay, seeder or AlterSend server. The receiver rejects
  relay requests and dials the address observed by the DHT. It does not
  run active hole punching. **Receiving between two home networks can fail.**
  Peeroxide 1.8.3 cannot disable file relays on its hole-punching dial.
  Random-port NATs, networks without NAT loopback and UDP filters can also
  prevent a connection.
- Hosting waits until cancellation or 24 hours. Joining waits up to 60 seconds.
  `search_for` can shorten either wait. `Error::NoDirectPath` means no peer
  proved the code over a direct path in time. A wrong code can give the same result.
- Three minutes for each file choice, including the first. Other network
  waits during transfer have a 30-second limit. Unrelated control messages
  such as device recognition do not restart these timers.
  The app controls its own storage times. Path events are emitted when the
  transport supplies the address. Do not log those events, offers, codes or
  dependency transport traces.
- Control version 1, drive files in order, up to 10,000 files, 1 MiB per
  JSON message and 64 GiB per file. The worklet requests all chunk indices
  in one message. File data moves in 64 KiB to 4 MiB chunks. No text,
  empty directories, links, online copies, pairing or browsers.
- [Tested on Linux](../../docs/protocol/compatibility/bridges.md#the-altersend-crate)
  against the tagged source under Node. The released apps, other platforms
  and public-network operation of the crate remain untested.
