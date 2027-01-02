# peerdrop-kdeconnect

An optional [PeerDrop](https://github.com/Today20092/peerdrop) adapter for [KDE Connect](https://kdeconnect.kde.org), which links phones and computers on one local network. It finds and pairs devices, sends files to them and receives theirs. **Not finished:** the `peerdrop` command does not use it yet ([#564](https://github.com/Today20092/peerdrop/issues/564)).

It speaks protocol version 8 and names file sharing as its only ability. It has no clipboard, notifications, remote input or any other KDE Connect feature. It was written from the [protocol reference](https://invent.kde.org/network/kdeconnect-meta/-/blob/master/protocol.md) and from what the program was seen to do. It contains no KDE Connect code.

**Pair only on a network you trust.** Both screens show the same 8 characters. KDE Connect's protocol makes them short, so they are a check between two people and no proof against everybody. After pairing, each connection has to show the certificate that was saved.

**What it can say about a file.** KDE Connect has no receipt. A file that went out whole is `Unconfirmed`, never "received" or "saved". In the other direction each file is checked for its size alone, as KDE Connect sends no checksum.

**One question for several files.** A device names its files one at a time, with the number and the size of all. So the app asks once, and can show only the first name. The yes ends at that number, that size, or when the connection to that device closes. Anything more is refused, and each later name is checked and reported as it arrives.

**A refused file.** KDE Connect has no message for a no, and offers nothing else while a file waits. So this side connects to the refused file's port at the paired device's own address, and leaves before the first byte. Nothing of the file is stored.

**Empty files.** KDE Connect 25.12.3 offers no more files after an empty one of its own. The files after it do not arrive, and the receive ends with a timeout. Send an empty file last, or on its own.

To try it with a device on your network, with a folder for what it sends and a file for it:

```sh
cargo run -p peerdrop-kdeconnect --example files received photo.jpg
```

No person outside the project has reviewed its security.

Licensed under MIT or Apache-2.0, at your choice.
