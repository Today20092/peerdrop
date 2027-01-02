# Quick Share on a real Android phone, 1 January 2027

**It works both ways, but wait before building an adapter.** A Galaxy S25 Ultra with the built-in
Quick Share and this program on Windows 11 exchanged one generated 1 MiB file each way over Wi-Fi.
One phone is not enough: others report newer phones that do not list a computer on the network
alone, and Google can change Quick Share without notice.

Trial for [#565](https://github.com/Today20092/peerdrop/issues/565). It is not an adapter crate.
Android 17, One UI 9, Quick Share 13.9.10.5, Google Play services 26.49.34.

| Direction | Phone's Bluetooth on | Phone's Bluetooth off |
| --- | --- | --- |
| Phone to computer | 3 of 3 arrived | Not possible: the phone asks to turn Bluetooth on |
| Computer to phone | 3 of 3 arrived | 1 of 1 arrived, after the phone opened the sender's QR link |

In all seven transfers the four digits were equal on both sides and so was the SHA-256. One of the
three in each row with Bluetooth on ran with the phone's VPN on. In one more run nobody tapped Accept,
and the phone answered `TIMED_OUT` after 30 seconds. [The full table](https://github.com/Today20092/peerdrop/issues/565#issuecomment-8298556133).

The phone ran against [commit 7470af9a](https://github.com/Today20092/peerdrop/commit/7470af9a). Later the
review changed how the program saves a file and when it confirms one. Only the self-check has run since.

## What a person does on the phone

- **To receive:** open Quick Share, choose "Everyone", compare the digits and tap Accept within
  30 seconds. With Bluetooth off, also open the sender's QR link. Choosing "Everyone" seemed to
  turn Bluetooth on by itself.
- **To send:** turn Bluetooth on, share the file to Quick Share and tap the computer's name.

The computer needs no Bluetooth. This program never uses it.

## The steps, and what is not known

Google publishes the [message definitions](https://github.com/google/nearby/blob/main/sharing/proto/wire_format.proto)
without a description of the whole protocol. The order comes from
[NearDrop's notes](https://github.com/grishka/NearDrop/blob/master/PROTOCOL.md) and from the MIT
library [quickshare-cli-py](https://github.com/adityatelange/quickshare-cli-py), which this trial uses
at a fixed commit. No code came from rquickshare, which is GPL-3.0.

| Step | What happens | Unknown or weak |
| --- | --- | --- |
| Discovery | The receiver announces `_FC9F5ED42C8A._tcp` by mDNS and listens on TCP | The phone announced 17 bytes of endpoint info, and 54 after the QR link. We did not decode the rest |
| Bluetooth signal | NearDrop says a sender's Bluetooth signal makes Android announce itself | Not needed here with "Everyone" chosen. We did not test the signal |
| QR link | `https://quickshare.google/qrcode#key=` and a fresh public key. Opening it makes the phone announce itself | The trial does not use the key to prove who the phone is |
| Encryption | UKEY2 key exchange, then AES-256-CBC with HMAC-SHA256 and message numbers | No outside review of this program |
| PIN | Both sides derive four digits from the key exchange | Only the comparison by a person shows who is there. A name proves nothing |
| Certificates | Google accounts let known devices skip the digits | Not available to us: both sides answer "unable" |
| Transfer | Offer, answer, file chunks, disconnect | The phone asked for a faster connection (`BANDWIDTH_UPGRADE_RETRY`). The trial ignored it and the file still came |
| Receipt | None came | The phone only closed the connection, so a send is `Unconfirmed` |

## What an update by Google can break

Quick Share arrives through app and Play services updates, so a phone can change overnight.

- **Discovery**, the weakest part. [Pixel 10 owners report](https://github.com/Martichou/rquickshare/issues/425)
  that the phone leaves Wi-Fi while it searches, and does not list a computer that is only on the
  network. We have no Pixel to check.
- **The QR link and the Bluetooth rule.** Neither is a documented promise.
- **The messages.** Google changed `wire_format.proto` five times from August to November 2026. Old
  fields kept working here.
- **Who may send.** Google could require its certificates. Then no outside program could take part.

## Recommendation: wait

Build it, marked experimental, when these are true:

1. A phone that is not made by Samsung exchanges files with this program.
2. Decline, cancel, several files and a file over 1 GiB work.
3. One of the Rust programs with a permissive licence, or our own code, passes the same trial.
   None was run here.

An adapter would report at most `Unconfirmed` for a send, show the digits before any byte moves, and
offer the QR link. Until then [LocalSend](../../crates/peerdrop-localsend/README.md) reaches
Android, if the person installs it.

Not shown: other phones and versions, folders, large files, decline and cancel, "Contacts" and "Your
devices", scanning the QR code with a camera (`adb` opened the link), and Quick Share closed.

## Run again

Use generated files only. Put the phone's Wi-Fi address in `phone`. Discovery uses multicast on the
local network. Only the chosen address can exchange a file. Start with unused paths for `code`, `qr`,
`got.bin` and `got.bin.part`. When prompted, write the phone's four digits into `code`. The trial
waits for a match before sending or accepting a file.

```sh
uv run --frozen check_trial.py  # the program against itself, on loopback
uv run --frozen trial.py make expected.bin
uv run --frozen trial.py receive --peer-file phone --code-file code --expect expected.bin --out got.bin
uv run --frozen trial.py send --peer-file phone --code-file code --qr-file qr expected.bin
```

For `receive`, first put `expected.bin` on the phone. The trial accepts one file of that size, never text
or Wi-Fi passwords. It saves `got.bin` and sends a receipt only after the SHA-256 matches. An incoming
connection needs a firewall that allows it.
