# peerdrop-sendme

Receive from [sendme](https://github.com/n0-computer/sendme), and send to it, in an app that uses `peerdrop`:
the same `Accepted`, `Destination`, `Outgoing`, `Cancel` and `Events`. It keeps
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

To send, from version 0.1.1 on:

```rust,ignore
// Reads every file once. The builder says how to bind; its key is replaced by a new one.
let offer = peerdrop_sendme::offer(files, builder, &[], cancel).await?;
hand_over(offer.ticket().expose()); // a secret: only for the receiver
let report = offer.send(events).await;
```

- **Do not delete the originals because of it.** `report.sent()` means that the other device acknowledged every byte. sendme
  never says that it saved them, so each item is `Unconfirmed` at best.
- Whoever has the ticket can fetch the files. The ticket holds the addresses of your device, local ones too.
- One device at a time. One that leaves can come back at once. One that is silent or takes nothing for 30 seconds loses its
  place, so a receiver that crashed can come back after about that time. `sendme receive` then goes on with what it has. Such a send ends with `Error::Unproven`.
- It ends when every byte arrived and the receiver left, by your `cancel`, when a file changed, or after a day without anybody.
  It also ends once it read or sent about four times the size of the files and their names (and 16 MiB), so that nobody can use the
  line without end. Going on far into a big file counts what has to be read again. The ticket is dead afterwards.
- Someone with the ticket can still keep the place by reading slowly, until you cancel.
- The hashes stay in memory: about 4 MB for each GB.
- `sendme receive` takes its ticket on the command line, where other programs of that device can read it.

It received from the unmodified sendme 0.37.3
[between two Windows computers](https://github.com/Today20092/peerdrop/blob/main/docs/protocol/compatibility/bridges.md#the-sendme-crate-and-the-command)
that met over a relay and then connected directly, and sent to it between two that connected directly, and on one Linux
computer. It is **not yet tested** with files that go over a relay, or on macOS. It does not go on with a receive
that broke, or run in browsers.

**No person outside the project has reviewed its security**, only AI models. See
[the security policy](https://github.com/Today20092/peerdrop/blob/main/SECURITY.md).

Try it from a checkout of the repository: `cargo run -p peerdrop-sendme --example receive -- FOLDER`, then paste the ticket.
To send: `cargo run -p peerdrop-sendme --example send -- NEW_TICKET_FILE PATHS`.
