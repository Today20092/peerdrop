# Portable Android test

An arm64 APK that runs one receive test on the phone itself. After install it needs no ADB.

The app binds TCP 42734 on the phone's Tailscale IPv4 address and answers only the operator's address. It runs `peerdrop serve --once --local --route-policy direct_only --timeout 15m` in a private home and makes a grant for one send of at most 1 MiB.

| Request | Reply |
| --- | --- |
| `GET /plan` | `1` |
| `GET /status` | `0`, then `1` once `sample.bin` is verified |
| `GET /grant/0` | the grant link. It is a secret |

A pass means the inbox holds only `sample.bin`, 1,048,576 bytes, SHA-256 `a4f60230a68cc7015c372bb8f667c3fa529d380556bbabcfa16a32fbc13e566f`. Status stays at `1` for 60 seconds, then the app removes the test files. Leaving the app stops the test.

## Build on Windows

The same tools as [the recovery trial](../README.md). From the repository root:

```powershell
$env:ANDROID_NDK_HOME = "$env:LOCALAPPDATA/Android/Sdk/ndk/28.2.13676358"
cargo ndk -t arm64-v8a --platform 28 build --release --locked -p peerdrop-cli
./scripts/android/portable/build.ps1
```

The APK is `scripts/android/portable/out/peerdrop-portable.apk`, signed with the Android debug key.

## Run

1. Install the APK, turn Tailscale on, open **PeerDrop portable test**, check both addresses and tap **Start test**.
2. On the sender, use the [portable runner](../../portable/README.md) with `--quick`. It generates the exact sample and handles the one-use link privately. Keep the phone screen open until verification finishes.
