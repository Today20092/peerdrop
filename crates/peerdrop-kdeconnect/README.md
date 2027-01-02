# peerdrop-kdeconnect

An optional [PeerDrop](https://github.com/Today20092/peerdrop) adapter for [KDE Connect](https://kdeconnect.kde.org), which links phones and computers on one local network. **Not finished:** it finds and pairs devices. Sending and receiving files comes next ([#564](https://github.com/Today20092/peerdrop/issues/564)).

It speaks protocol version 8 and names file sharing as its only ability. It has no clipboard, notifications, remote input or any other KDE Connect feature. It was written from the [protocol reference](https://invent.kde.org/network/kdeconnect-meta/-/blob/master/protocol.md) and from what the program was seen to do. It contains no KDE Connect code.

**Pair only on a network you trust.** Both screens show the same 8 characters. KDE Connect's protocol makes them short, so they are a check between two people and no proof against everybody. After pairing, each connection has to show the certificate that was saved.

To try it with a device on your network, which you then pair by answering `y` here:

```sh
cargo run -p peerdrop-kdeconnect --example pair
```

No person outside the project has reviewed its security.

Licensed under MIT or Apache-2.0, at your choice.
