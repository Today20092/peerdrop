# Trial: the web page connects directly, by WebRTC

An experiment for [#166](https://github.com/Today20092/peerdrop/issues/166), off in every normal build. No part of the protocol, and nothing may depend on it.

Today every byte of the [web page](../web/README.md) goes through a relay. Here two devices open a WebRTC data channel, and **the usual PeerDrop connection runs inside it**. The identity keys, the encryption, the offer, the person's yes and the receipts are the ones of every other transfer. The earlier experiment [`rtc`](../../docs/protocol/extensions/rtc-binding.md) replaced all that with its own.

1. Both devices meet through the relay, as today. Over that connection they say whether they want this, and with which route policy.
2. Only then does each look up its addresses and tell them.
3. The data channel opens, and a second iroh endpoint uses it as its [custom transport](https://docs.rs/iroh/latest/iroh/endpoint/transports/index.html). That endpoint has no relay and no IP socket, so a file byte cannot take another way.

- **Both people switch it on.** The page says that the other device then sees this device's network address before anyone accepts a file.
- **Only `auto`.** Any other route policy on either side is refused before an address is looked up. No side can see whether the other uses a TURN server.
- **No server besides the relay.** No STUN, no TURN. Entries of the type `relay` are refused.
- **No way back to the relay.** A failure is a result.
- **What the other side tells is checked** (`signal.rs`): 8 KiB a message, 16 addresses, and only plain addresses or a browser's `.local` name. Each side builds its own session description from that.

If iroh ships [its own WebRTC transport](https://github.com/n0-computer/iroh/discussions/4024), use that and delete this.

| File | Job |
| --- | --- |
| [`crates/peerdrop-web/src/trial`](../../crates/peerdrop-web/src/trial) | The agreement (`signal.rs`), the transport (`pipe.rs`) and the page's engine (`mod.rs`), behind `--cfg peerdrop_webrtc_trial` |
| `page/` | The switch, and the browser's WebRTC |
| `src/` | A native peer with [`str0m`](https://github.com/algesten/str0m), in a workspace of its own |
| `trial.py` | The checks and the measurements in Chromium |

## Run it

```sh
interop/webrtc-trial/build.sh target/webrtc-page
cargo test --manifest-path interop/webrtc-trial/Cargo.toml
cargo build --release --manifest-path interop/webrtc-trial/Cargo.toml
TOOL=interop/webrtc-trial/target/release/webrtc-trial
uv run --frozen --project interop/python python interop/webrtc-trial/trial.py target/webrtc-page $TOOL refusals
```

The tests and `refusals` stay on 127.0.0.1 and start no WebRTC in a browser. `measure` does, and Chromium then listens on the real addresses of the computer. So run it only where no firewall asks:

```sh
uv run --frozen --project interop/python python interop/webrtc-trial/trial.py target/webrtc-page $TOOL measure \
  --bind LAN_IP --relay home=http://127.0.0.1:7443/ --relay home-unlimited=http://127.0.0.1:7444/ --out trial.json
```

## Limits set before measuring

| On one network | Go on | Drop |
| --- | --- | --- |
| Connections, each pair | 9 of 10 or more | fewer |
| Median speed against the same page through a home relay with its default limits | twice as fast or more | less |
| File bytes through the relay | 0 | any |

Going on needs all three. One miss is enough to drop it.
