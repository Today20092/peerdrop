# PeerDrop commands



- **Move files from a script or a terminal:** [the `peerdrop` command](#install-the-command).
- **Let an AI agent do it:** [the skill](#give-it-to-an-ai-agent) that comes with the command.
- **Build it into a Rust program:** [the library](https://github.com/Today20092/peerdrop/tree/main/crates/peerdrop).
- **Write your own, in any language:** [the spec](https://github.com/Today20092/peerdrop/blob/main/docs/protocol/peerdrop-v1.md) and [its test cases](#write-your-own).
- **Report a problem:** [the issue tracker](https://github.com/Today20092/peerdrop/issues).

## Install the command

You need [Rust](https://rustup.rs) and a C compiler. Then:

```sh
cargo install --locked --git https://github.com/Today20092/peerdrop peerdrop-cli
```

No release has been published yet, so there is nothing to download. If somebody gives you an [archive](#build-an-archive), you need neither Rust nor a compiler. Compare its checksum, unpack it, and put the folder on your `PATH`:

```sh
sha256sum -c peerdrop-*.sha256          # on macOS: shasum -a 256 -c
tar -xzf peerdrop-*.tar.gz
```

On Windows, `Get-FileHash FILE` in PowerShell shows the checksum, and File Explorer unpacks the `.zip`. The checksum proves that the file is whole, not who made it: the archives are not signed, so Windows and macOS may warn you. On Linux you need glibc 2.35 or later, as in Ubuntu 22.04.

Every command prints one JSON object and exits when it knows how the transfer ended. Act on `ok`, `reason` and `next`: `next` holds the commands that go on from there. `serve` and `pair` keep running, and print one JSON object on a line for each event.

## Send files to a program

On the machine that receives, start the server and leave it running:

```sh
peerdrop serve
```

In another terminal there, allow one thing: to send into `inbox`, for a day.

```sh
peerdrop token create --into ./inbox --expires 24h --link-file inbox.secret
```

`inbox.secret` is a password for that one folder. Bring it to the other machine over a private channel, and send from there:

```sh
peerdrop send ./report.pdf ./photos --to inbox.secret
```

It is done when `state` is `arrived`: the receiver has checked and saved every file.

```json
{
	"v": 1,
	"ok": true,
	"id": "53bb3a67989aacf722166101193c8e15",
	"state": "arrived"
}
```

That is a shortened reply. The real one also lists every item.

To leave room on a slow line for everything else, cap the speed. `--max-rate` counts bytes per second over all files at once, with K, M or G in steps of 1024. A slow rate never times the transfer out. `retry` does not remember it: give it again. A retry of a `fetch` sends nothing, so it has no use there.

```sh
peerdrop send ./backup.tar --to inbox.secret --max-rate 2M
```

## Send with a spoken code (experiment)

**Nobody outside this project has reviewed the cryptography of this yet.** It is off unless you turn it on, and the options may change. Use a link for anything that matters.

On the machine that receives:

```sh
peerdrop serve --inbox ./inbox --experimental-code
```

It prints a code such as `417-abandon-zebra-useful`. Say it to the other person, for example on the phone. It works once, for ten minutes, and for three tries. On the other machine, on the same network, type the code after this starts:

```sh
peerdrop send ./report.pdf --experimental-code -
```

On a Mac with macOS 15 or later, an app that runs the command for you, such as an editor, needs your permission: System Settings > Privacy & Security > Local Network. Without it, nobody is found. The Terminal app needs none.

Both machines then show the same six-digit `number`. Compare it, and answer with `peerdrop approve ID` on the machine that receives.

## Pair two devices (experiment)

This is as new and as little reviewed as the spoken codes, and off in the same way. Two devices that are paired know each other by name, also when they aren't visible to others. It gives no access to files: the person is still asked about each transfer, unless it has a token.

On the first device, then on the second with the code in a file:

```sh
peerdrop pair open --experimental-code --name desk
peerdrop pair join --experimental-code code.secret --name laptop
```

Both show the same six-digit `number`. Compare it, then answer with `peerdrop approve ID` on both. `peerdrop pair list` shows the paired devices, and their ids work with `--to`.

A device that was set up anew has another key. If a paired device has its name, `pair open` ends with `key_changed` and names that device in `device`, and `pair join` ends with `key_changed` once both said yes, with the name in its `message`. Ask the user whether it is the same device. If so, pair again with `--replace DEVICE`, by its id or name from `pair list`: the question shows it in `replaces`, and only that one is unpaired. `--label` gives the new one another name instead.

`peerdrop unpair ID` ends it on this device. A link that you gave the device is a permission of its own and still works. The reply names those links, and `--revoke-tokens` ends them too.

## Share files for a program to fetch

This link allows one thing as well: to fetch `album`.

```sh
peerdrop token create --share ./album --uses 1 --link-file album.secret
```

On the other machine:

```sh
peerdrop fetch --from album.secret --into ./downloads
```

A file there is never written over: the new one gets a number. `--replace` puts the new one in its place instead. To share a short message as well, add `--text "Read the notes first"` when you create the token.

## Send files to Waft

1. The person opens **Settings > App access > Allow an app** in Waft, and picks a folder, how long it lasts, and whether Waft asks each time.
2. They save the link in a file, such as `waft.secret`, that only your program can read.
3. Send to it:

```sh
peerdrop send ./report.pdf --to waft.secret
```

If Waft asks each time, the command waits for the person. `--answer-timeout 2m` sets how long.

On the same network you can also offer files with no link, when Waft's discoverability is **Everyone**. Waft shows who asks, and always asks the person first:

```sh
peerdrop discover
```

The reply holds an `id` for each device. Use it as the address: `peerdrop send ./report.pdf --to ID`.

When many PeerDrop devices share a network, each one answers the search only every few seconds, to keep the traffic low. `discover` can then miss a device: give it more time with `--time 10s`. `send --to ID` waits up to 30 seconds to see the device, and then connects where it saw it.

Some networks block this search, and some systems don't permit it. A link works there too: the person copies it or shows its QR code. Both devices can also join the hotspot of one phone. Neither needs the internet.

## Get files from Waft

Make a link to a folder of yours, as [above](#send-files-to-a-program), but add `--protocol 1`: Waft doesn't read links of version 2 yet. Give it to the person. They paste it into **Link or code** on Waft's Receive screen, and Waft asks what to send.

A link to files you share goes in the same place, also with `--protocol 1`, and Waft fetches them.

## Stay on this network

With `--route-policy local_only` on both machines, PeerDrop uses no relay and no lookup, and connects only over the network that both devices are on. It does not go over a VPN, and it ignores devices that call from elsewhere. If the other device is not on this network, the transfer stops with `no_route`.

What it cannot promise everywhere ([evidence](protocol/local-only-platforms.md)):

- **macOS:** after the Mac leaves the network, some encrypted packets may go out by another way, such as a VPN, until PeerDrop notices: about a tenth of a second during a transfer. Linux and Windows send none.
- **A VPN that looks like a network card** (TAP, ZeroTier) counts as this network.
- **Finding devices nearby** goes out on the network that the system chooses for it, which may be a VPN that takes all traffic. Use a link if that matters.

## Use only your own servers

By default PeerDrop finds devices and gets past routers with the public servers of [n0](https://n0.computer). With `--route-policy private_only` it never contacts those. Name your own instead, on both machines:

```sh
peerdrop serve --route-policy private_only --relay https://relay.example --lookup https://dns.example/pkarr
peerdrop send ./report.pdf --to inbox.secret --route-policy private_only --relay https://relay.example --lookup https://dns.example/pkarr
```

- `--relay`: an [iroh relay](https://github.com/n0-computer/iroh/tree/main/iroh-relay). Encrypted bytes pass through it when there is no direct way.
- `--lookup`: where devices publish and find addresses. It takes a pkarr server (such as [iroh-dns-server](https://github.com/n0-computer/iroh/tree/main/iroh-dns-server)), `dns://IP:PORT/DOMAIN`, `dns://IP` for names only, or `dht`. The DHT is public: strangers can look up the relay of a device whose id they know.
- `--ca FILE`: the certificate of your own authority, if your servers use one.

All three are optional, and the first two can be given more than once. Without any, only the addresses in the link are tried. If your servers don't answer, the transfer stops with `no_route` and uses no others. The names of your servers are looked up in the system's DNS, unless you give a `dns://` server.

In the reply, `path` says which way a transfer went: `{"direct": "192.168.1.5:4000"}` or `{"relay": "https://relay.example/"}`.

## Pause or cancel

While a transfer runs, use another terminal, on either device:

```sh
peerdrop pause ID
peerdrop cancel ID --item photos/large.mov
```

`pause` keeps what arrived. `peerdrop retry ID`, on the device that started the transfer, goes on from there. `cancel` is final. Both stop the whole transfer, or only the files you name with `--item`. A transfer over version 1 can only be cancelled as a whole.

An app moving to the background can run `peerdrop pause ID --backgrounded` for each active transfer. This tells the peer why the whole transfer paused. It cannot be combined with `--item`. If the OS stops the process before the message arrives, the peer may report a lost connection. Retry with the same ID in either case.

## When it did not arrive

The reply has a `reason` that never changes its name, and the `id` of the transfer. Go on with that id. What arrived is not sent again.

- `connection_lost`, `timeout` or `items_failed`: run `peerdrop retry ID`.
- `no_route`: the `--route-policy` of one side allows no connection between these two, or your own relay does not answer. Get both on the same network, check your servers, or choose another route. If it was lost in the middle of a transfer, what arrived is kept, and `peerdrop retry ID` goes on from there.
- `unconfirmed`: run `peerdrop check ID`. It asks the receiver and sends nothing.
- `token_invalid`, `token_expired` or `token_used_up`: the link is over. Ask for a new one.
- `user_declined`: a person said no. Stop.
- `unauthorized`: that device takes nothing without a link, or isn't visible to everyone.

To find a transfer whose id you lost, or to set a limit on the whole transfer:

```sh
peerdrop list
peerdrop send ./backup.tar --to inbox.secret --timeout 30m
```

`peerdrop describe` prints every command, option, reason and exit code as JSON.

## Ask for help

```sh
peerdrop doctor
peerdrop send ./backup.tar --to inbox.secret --trace-out trace.jsonl
```

`doctor` checks this computer and its network, and says what is wrong. `--trace-out` writes what happens in one transfer to a new file; `fetch`, `retry` and `serve` have it too. Both hold only numbers and words from a fixed list. Peers and transfers are numbered. There is no name, address, id, link, token or file name in them, so you can put them in a [bug report](https://github.com/Today20092/peerdrop/blob/main/docs/report-a-bug.md). Don't post other output: it names your files and devices.

## Take access away

Give less in the first place. When you create a token, add `--uses 1`, `--max-total-bytes 1000000000`, `--first-peer` (a copy of the link is of no use once somebody used it) or `--peer PEER_ID`. The `peerdrop` command has a new id for each transfer. So from it, `--first-peer` allows one transfer and its retries, and `--peer` is for other programs.

`peerdrop token list` shows the permissions you gave, and what is used of them. `peerdrop token revoke ID` ends one, and stops what it is transferring. In Waft, use **Settings > App access > Remove**.

## Give it to an AI agent

The command carries a [skill](https://github.com/Today20092/peerdrop/blob/main/crates/peerdrop-cli/skill/SKILL.md) that matches its version. Put it in your agent's folder of skills:

```sh
peerdrop skill --into ~/.claude/skills
```

Give the agent the name of a link file, not the link. The command refuses a secret link on its command line, so it stays out of logs and prompts.

## Build an archive

```sh
python scripts/package.py
```

It needs Rust, a C compiler and Python 3.12, and writes an archive for the system it runs on to `dist`, with the checksum beside it. Inside are the program, the skill that belongs to it, and the licences. Then it unpacks the archive in an empty folder and runs the commands of this guide with it, as two new users. It does this over the normal network, so the computer needs an address there.

Commit first and add `--twice`, and it builds the commit again in another folder and compares every byte. The same commit gives the same archive if the rest is the same too: the Rust version, the linker and system libraries, and the Python version, which compresses the archive. It prints the commit and the Rust version. Another Python may pack the same program into another archive.

On GitHub, the `package` workflow runs this on Windows (x86_64), Linux (x86_64, aarch64) and macOS (arm64, x86_64), and keeps the archives with the run. It publishes nothing.

## Write your own

[The spec](https://github.com/Today20092/peerdrop/blob/main/docs/protocol/peerdrop-v1.md) is written to be implemented without Waft's code. It is free to use: CC0-1.0, or MIT OR Apache-2.0.

- [The test cases](https://github.com/Today20092/peerdrop/tree/main/docs/protocol/fixtures) are plain JSON, and [this guide](https://github.com/Today20092/peerdrop/blob/main/docs/protocol/conformance.md) shows how to run them against any program.
- [A small Python version](https://github.com/Today20092/peerdrop/tree/main/interop/python) was written from the spec alone and exchanges files with Waft.

## What works today

- **The command and the Rust library:** Windows, macOS and Linux.
- **Waft on a computer or Android:** sends and receives, by link or on the same network, and lets programs in through App access. The Android app has been tested on an emulator, not yet on a phone.
- **Waft in a browser:** opens a program's link to send or receive. It has no App access and can't find programs on the network. Large files are slow, because a browser always goes through a relay.
- **iPhone:** there is no app yet.

The command writes links of version 2, which is a draft, and reads both. For a program that knows only version 1, such as Waft, create the token with `--protocol 1`. `serve` answers both.

Version 1 is frozen: what speaks it today will still work with later programs. Programs built on the draft (version 0) can't connect to it. [How to update one](https://github.com/Today20092/peerdrop/blob/main/docs/protocol/peerdrop-v1.md#7-version-1-and-later).
