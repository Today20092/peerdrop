# Android recovery trial

This debug APK runs the arm64 command in a private app directory. It opens a direct receiver on UDP 43218. A one-hour token grants writes to the test inbox. The activity watches `receiving` and `received` events and asks each active transfer to pause from `onStop`. Android can kill it before the request finishes.

Use a dedicated test install. The APK is debuggable, includes a write fault injector and has no production UI. Keep the PC's test files and link in a new private directory. Remove the app and that directory after the run.

## Build on Windows

Use PowerShell 7.4 or later, JDK 21, the Android SDK and debug signing key, cargo-ndk and the Rust Android arm64 target. See [build.ps1](build.ps1) for SDK versions. From the repository root run

```powershell
$work = New-Item -ItemType Directory (Join-Path $env:TEMP (New-Guid))
$env:ANDROID_NDK_HOME = "$env:LOCALAPPDATA/Android/Sdk/ndk/28.2.13676358"
cargo ndk -t arm64-v8a --platform 28 build -p peerdrop-cli
./scripts/android/build.ps1 $work.FullName
adb install "$work/trial.apk"
```

Open PeerDrop trial on the phone. The first `ready` creates the link. Keep it secret. With a desktop build of `peerdrop` on PATH and a large test file in the working directory, run

```powershell
Set-Location $work
$env:PEERDROP_HOME = "$work/pc"
adb exec-out run-as io.peerdrop.trial cat files/link > link
peerdrop send large --id recovery --local --to link --max-rate 4M --progress --attempts 1
```

## Exercise the receiver

- After progress starts, go Home. Check `adb shell run-as io.peerdrop.trial tail files/events` for a paused result. Force-stop the test app and reopen it. Once the sender exits, run `peerdrop retry recovery --progress --attempts 1`. Repeat twice during progress with a direct force-stop. Keep the app data and the PC home throughout.
- Send a different file under a fresh ID. After progress starts, run `adb shell run-as io.peerdrop.trial chmod 500 files/inbox`. Wait for the failed save, restore mode 700, then retry that ID.
- For a file larger than 16 MiB, run `adb shell run-as io.peerdrop.trial touch files/quota` before a fresh send. The test shim makes positional writes at offsets of 16 MiB or more return EDQUOT. Remove the marker with `adb shell run-as io.peerdrop.trial rm files/quota` and retry.
- Inspect item reasons, resumed byte counts, `adb shell run-as io.peerdrop.trial du -ah files/inbox` and the final file count. Compare `Get-FileHash large` with `adb shell run-as io.peerdrop.trial sha256sum files/inbox/large`. Use distinct filenames for independent sends. A new ID represents a new delivery.
