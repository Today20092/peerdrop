# peerdrop

A Rust library for [PeerDrop](https://github.com/Today20092/peerdrop/blob/main/docs/protocol/peerdrop-v1.md), an open protocol that sends files directly between two programs. It needs no account and no service of ours, and it has no part of the Waft app in it.

It speaks version 1 of the protocol, `/peerdrop/1`, and the baseline of [version 2](https://github.com/Today20092/peerdrop/blob/main/docs/protocol/peerdrop-v2.md), a draft: files and folders to a receiver whose person says yes or who gave a token. A cut-off file goes on where it stopped, and a file that was saved is not saved again.

| Module             | What it does                                                                       |
| ------------------ | ---------------------------------------------------------------------------------- |
| `Node`             | A peer on its own iroh endpoint: makes links, connects, serves, finds peers nearby |
| `Session`          | The asking side: send, fetch, ask what became of a delivery                        |
| `Host` and `serve` | The answering side: who may send, and where files land                             |
| `Folder`           | Saves into one folder: no overwriting, no way out of it, resumes cut-off files     |
| `token`            | Permission for one program to do one thing, until it expires or you revoke it. It can be for one peer, and for so many uses or bytes |
| `private`          | Makes files and folders that only this user can read                               |
| `wire`             | The messages alone, with no networking                                             |
| `v2`               | Version 2: `Node::connect_v2` sends, and `serve` answers it beside version 1       |

## Add it to your program

It is not on crates.io yet, so take it from this repository. Put the commit that you tested in place of `COMMIT`:

```toml
[dependencies]
peerdrop = { git = "https://github.com/Today20092/peerdrop", rev = "COMMIT" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }

[patch.crates-io]
swarm-discovery = { git = "https://github.com/Today20092/peerdrop", rev = "COMMIT" }
```

You need Rust 1.92 and a C compiler. The last part brings [our fixes](https://github.com/Today20092/peerdrop/blob/main/vendor/swarm-discovery/WAFT.md) for finding devices on the local network, above all on Windows. It has to be in your own `Cargo.toml`, because Cargo ignores the patches of a dependency. Without it everything else works, links too.

[`examples/swap.rs`](examples/swap.rs) is a whole program that sends to a link and fetches from one. `scripts/peerdrop-clean-room.sh` builds it with the lines above in an empty folder outside this repository, and exchanges files with the `peerdrop` command.

A program that already has an iroh endpoint needs no `Node`: accept connections on `peerdrop::ALPN` and `peerdrop::v2::ALPN`, pass them to `serve`, and start a `Session` on its own connections.
