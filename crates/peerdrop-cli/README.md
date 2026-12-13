# peerdrop

Send files directly from one machine to another, from a script or an agent. No account required. Encrypted traffic may use a relay. Each command prints one JSON object, and exits only when it knows how the transfer ended.

It speaks [PeerDrop](https://github.com/Today20092/peerdrop/blob/main/docs/protocol/peerdrop-v1.md), an open protocol.

```sh
cargo install --locked --git https://github.com/Today20092/peerdrop peerdrop-cli
```

On the machine that receives:

```sh
peerdrop serve &
peerdrop token create --into ./inbox --uses 1 --link-file inbox.secret
```

The link is a secret that allows one thing: to send into that folder, once. Bring `inbox.secret` to the other machine over a private channel. There:

```sh
peerdrop send ./report.pdf --to inbox.secret
```

`"state":"arrived"` means the receiver has checked and saved the file. After anything else, run what `next` says: it goes on where the transfer stopped, and asks before it risks a second copy.

- To share a file instead: `peerdrop token create --share ./album --link-file album.secret`, and `peerdrop fetch --from album.secret --into ./album` on the other side.
- Every command, option, reason and exit code: `peerdrop describe`.
- For coding agents: `peerdrop skill --into ~/.claude/skills`, or any other folder of skills.
- In a program of your own: the [`peerdrop`](../peerdrop) library.

Its identity, tokens and transfers are in `~/.peerdrop`, or in `$PEERDROP_HOME`. Anyone who can read that folder can act as this machine.
