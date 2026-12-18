# Build the matching ABI with cargo ndk first.
param(
    [Parameter(Mandatory)] [string] $Output,
    [string] $Sdk = "$env:LOCALAPPDATA/Android/Sdk",
    [ValidateSet("arm64-v8a", "x86_64")] [string] $Abi = "arm64-v8a",
    [ValidateSet("debug", "release")] [string] $Profile = "debug"
)
$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true
$tools = "$Sdk/build-tools/36.0.0"
$android = "$Sdk/platforms/android-36/android.jar"
$target = (cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory
$arch = if ($Abi -eq "arm64-v8a") { "aarch64" } else { "x86_64" }
$triple = "$arch-linux-android"
$native = "$Sdk/ndk/28.2.13676358/toolchains/llvm/prebuilt/windows-x86_64/bin"
New-Item -Force -ItemType Directory "$Output/lib/$Abi" | Out-Null
Push-Location $Output
try {
    & "$native/llvm-strip.exe" -o "lib/$Abi/libpeerdrop.so" "$target/$triple/$Profile/peerdrop"
    & "$native/clang.exe" "--target=${triple}28" -shared -fPIC "$PSScriptRoot/quota.c" -o "lib/$Abi/libquota.so"
    javac --release 8 -classpath $android -d . "$PSScriptRoot/Trial.java"
    & "$tools/d8.bat" --lib $android --min-api 28 io/peerdrop/trial/Trial.class
    & "$tools/aapt.exe" package -f -M "$PSScriptRoot/AndroidManifest.xml" -I $android --min-sdk-version 28 --target-sdk-version 36 -F base.apk
    & "$tools/aapt.exe" add base.apk classes.dex "lib/$Abi/libpeerdrop.so" "lib/$Abi/libquota.so"
    & "$tools/zipalign.exe" -P 16 -f 4 base.apk trial.apk
    & "$tools/apksigner.bat" sign --ks "$HOME/.android/debug.keystore" --ks-pass pass:android trial.apk
} finally {
    Pop-Location
}
