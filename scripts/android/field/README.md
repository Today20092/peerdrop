# Phone on mobile data

A small app that runs the real `peerdrop` command on an Android phone and sends the results home. Use it to measure a phone on a mobile network when no cable or debugging connection is at hand. [Trials over a cable](../README.md) are the better choice when there is one.

You need a phone and a Linux computer on the same VPN, such as Tailscale. The VPN carries the app, its list of steps and the results. For most steps the phone leaves the VPN, so that PeerDrop has to find its own way between the two networks.

## Build

On Windows, with the Android SDK, a JDK and [cargo-ndk](https://github.com/bbqsrc/cargo-ndk):

```powershell
cargo ndk --target arm64-v8a --platform 28 build --release -p peerdrop-cli
scripts/android/field/build.ps1 -Output EMPTY_FOLDER -Operator VPN_ADDRESS:8790 -Megabytes 500
```

`-Megabytes` is what the app tells its user that a run costs.

## Run

On the computer at home:

```sh
python3 scripts/android/field/field.py --exe peerdrop --apk field.apk \
  --bind VPN_ADDRESS:8790 --phone PHONE_VPN_ADDRESS --out results.json
```

It answers only the phone's address. Open `http://VPN_ADDRESS:8790/` on the phone, install the app, turn Wi-Fi off and tap **Start**. The app asks for the VPN to be turned off once and on again at the end. The run takes about ten minutes. `--only cut whole` runs just the steps whose names start so.

## What it checks

| Steps | Question |
| --- | --- |
| `vpn-*` | Does it work while the VPN is on? It may still find a way beside it: `route` says which |
| `direct-*`, three times each way | Do the two networks let the peers connect without a relay? |
| `whole-fetch`, `tiny-fetch`, `tree-fetch` | How long do 100 MB, 2,000 small files and 25,000 folders take? |
| `cut-*` | After the program is killed halfway, does `retry` go on from there? |

The file with the results holds times, routes by kind, exit codes and whether the bytes are the same. It holds no addresses and no links. Remove the app afterwards.
