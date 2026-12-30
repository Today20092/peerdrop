# peerdrop

Send files directly from one machine to another, from a script or an agent. No account required. Encrypted traffic may use a relay. Each command prints one JSON object, and exits only when it knows how the transfer ended.

It speaks PeerDrop, an open protocol, in [version 1](https://github.com/Today20092/peerdrop/blob/v0.3.0/docs/protocol/peerdrop-v1.md) and [version 2](https://github.com/Today20092/peerdrop/blob/v0.3.0/docs/protocol/peerdrop-v2.md). Links are of version 2 unless you add `--protocol 1`, for a program that knows only version 1.

On Linux and macOS:

```sh
curl -fsSL https://github.com/Today20092/peerdrop/releases/latest/download/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://github.com/Today20092/peerdrop/releases/latest/download/install.ps1 | iex
```

Check `peerdrop --version` after installing. To build this version from its Git tag, use Rust and a C compiler and run `cargo install --locked --git https://github.com/Today20092/peerdrop --tag v0.3.2 peerdrop-cli`. To install from [crates.io](https://crates.io/crates/peerdrop-cli/0.3.2), run `cargo install --locked --version '=0.3.2' peerdrop-cli`.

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
- To pause, or to stop some files: `peerdrop pause ID` and `peerdrop cancel ID --item NAME`.
- To report a problem: `peerdrop doctor`, or `--trace-out FILE` on a transfer. They hold no name, address or secret.
- Every command, option, reason and exit code: `peerdrop describe`.
- For coding agents: `peerdrop skill --into ~/.claude/skills`, or any other folder of skills.
- In a program of your own: the [`peerdrop`](../peerdrop) library.

Its identity, tokens and transfers are in `~/.peerdrop`, or in `$PEERDROP_HOME`. Anyone who can read that folder can act as this machine.
