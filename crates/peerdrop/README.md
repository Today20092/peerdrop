# peerdrop

A Rust library for [PeerDrop](https://github.com/Today20092/peerdrop/blob/v0.3.0/docs/protocol/peerdrop-v1.md), an open protocol that sends files directly between two programs. It needs no account and no service of ours, and it has no part of the Waft app in it.

It speaks version 1 of the protocol, `/peerdrop/1`, and [version 2](https://github.com/Today20092/peerdrop/blob/v0.3.0/docs/protocol/peerdrop-v2.md), with all seven of its capabilities: files and folders to a receiver whose person says yes or who gave a token. A cut-off file goes on where it stopped, and a file that was saved is not saved again.

| Module             | What it does                                                                       |
| ------------------ | ---------------------------------------------------------------------------------- |
| `Node`             | A peer on its own iroh endpoint: makes links, connects, serves, finds peers nearby |
| `Dialer`           | Connects from an iroh endpoint of your own, also when only one address of the peer works |
| `Session`          | The asking side: send, fetch, ask what became of a delivery                        |
| `Host` and `serve` | The answering side: who may send, and where files land                             |
| `Folder`           | Saves into one folder: no overwriting, no way out of it, resumes cut-off files     |
| `token`            | Permission for one program to do one thing, until it expires or you revoke it. It can be for one peer, and for so many uses or bytes |
| `private`          | Makes files and folders that only this user can read                               |
| `relay_server`     | Lets a native app run a relay for the devices it allows. Enable the optional `relay-server` feature |
| `wire`             | The messages alone, with no networking                                             |
| `v2`               | Version 2: `Node::connect_v2` sends, and `serve` answers it beside version 1       |

## Add it to your program

For [crates.io](https://crates.io/crates/peerdrop/0.3.1), replace the Git line below with `peerdrop = "0.3.1"`. Keep the lockfile to reproduce the exact version you tested. To build from source, put the commit you tested in place of `COMMIT`.

```toml
[dependencies]
peerdrop = { git = "https://github.com/Today20092/peerdrop", rev = "COMMIT" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

You need Rust 1.92 and a C compiler. The library includes the Windows discovery fixes. No Cargo patch is needed.

[`examples/swap.rs`](examples/swap.rs) is a whole program that sends to a link and fetches from one. `scripts/peerdrop-clean-room.sh` builds it with the lines above in an empty folder outside this repository, and exchanges files with the `peerdrop` command.

A program that already has an iroh endpoint needs no `Node`: accept connections on `peerdrop::ALPN` and `peerdrop::v2::ALPN`, pass them to `serve`, and start a `Session` on its own connections. Make those with `Dialer`, not with the endpoint, as `Node` does:

```rust,ignore
let dialer = peerdrop::Dialer::new(endpoint.clone()); // one for as long as the endpoint
let conn = dialer.connect(peer, peerdrop::v2::ALPN, ConnectOptions::new()).await?;
// At the end, so that the last messages get out:
dialer.close().await;
endpoint.close().await;
```

A peer can have an address whose answers get lost, for example on a phone with a VPN. The endpoint alone then never connects, although another address works.

`Dialer` then tries each address alone from new sockets. It leaves that out for an endpoint that keeps off a network on purpose: one that only uses relays, or is bound to one address.

Use `peerdrop::v2::transport()` for PeerDrop's QUIC settings. If your app sets its own windows or keep-alive interval, pass `peerdrop::v2::congestion()` to the transport builder's `congestion_controller_factory` so idle traffic does not limit the next transfer.

## Find peers on the local network

`Node::nearby`, or `nearby::Nearby::attach` on your own endpoint, is all the mDNS an app needs.

- `set_advertise` shows this peer or hides it while finding goes on. A hidden or dropped peer says no goodbye: others report `Sighting::Gone` after about 3 s with one or two peers on the network, and about a second more for each further one. Programs with another mDNS library may list it for up to two minutes.
- Dropping `Nearby` stops its sockets and tasks, so keep it while the app needs it. After a network change, call `refresh`: a hidden peer stays hidden, and the streams of `watch` end, so watch again.
- `watch_detailed` adds each peer's `rev`. Ask a peer for its labels again only when `rev` changes, and call `details_changed` when your own change.
- `attach_with` and `NearbyOptions::service` run a private service beside `peerdrop`, with your own `user_data`. Everyone on the network reads it, so put no names in it. Don't use it on the endpoint of a `private_only` `Node`: the relays that peers name are not checked against its list.

## Send several jobs to the same peer

Set `NodeOptions::route_policy` before connecting. Use one offer for files that belong together. For independent jobs over v2, call `session.negotiated().has(v2::capability::MULTI_TRANSFER)` after `Node::connect_v2`. With that capability, `session.keep_outbound()?` gives you a cloneable client for `send`, `fetch` and `check`. It declines transfers initiated by the other peer. Use `keep(host)` to accept incoming work, or a single `Session::send` or `Session::fetch` if the capability is absent. Call `end().await` when finished. [The API example](src/v2/client.rs) shows both branches.

Persist the sender identity and `SendOptions::delivery_id` before a job that must survive a restart. Inspect each item's `SendEnd`. Only `Saved` confirms a save. `Received` confirms bytes, and `Unconfirmed` calls for a delivery check before you risk a duplicate. Keep the same ID for an unchanged retry. Use a fresh ID for changed content.
