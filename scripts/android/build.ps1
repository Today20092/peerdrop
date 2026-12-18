# Run after cargo ndk -t arm64-v8a --platform 28 build -p peerdrop-cli
param([Parameter(Mandatory)] [string] $Output, [string] $Sdk = "$env:LOCALAPPDATA/Android/Sdk")
$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true
$tools = "$Sdk/build-tools/36.0.0"
$android = "$Sdk/platforms/android-36/android.jar"
$target = (cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory
New-Item -Force -ItemType Directory "$Output/lib/arm64-v8a" | Out-Null
Push-Location $Output
try {
    & "$Sdk/ndk/28.2.13676358/toolchains/llvm/prebuilt/windows-x86_64/bin/llvm-strip.exe" -o lib/arm64-v8a/libpeerdrop.so "$target/aarch64-linux-android/debug/peerdrop"
    & "$Sdk/ndk/28.2.13676358/toolchains/llvm/prebuilt/windows-x86_64/bin/clang.exe" --target=aarch64-linux-android28 -shared -fPIC "$PSScriptRoot/quota.c" -o lib/arm64-v8a/libquota.so
    javac --release 8 -classpath $android -d . "$PSScriptRoot/Trial.java"
    & "$tools/d8.bat" --lib $android --min-api 28 io/peerdrop/trial/Trial.class
    & "$tools/aapt.exe" package -f -M "$PSScriptRoot/AndroidManifest.xml" -I $android --min-sdk-version 28 --target-sdk-version 36 -F base.apk
    & "$tools/aapt.exe" add base.apk classes.dex lib/arm64-v8a/libpeerdrop.so lib/arm64-v8a/libquota.so
    & "$tools/zipalign.exe" -f 4 base.apk trial.apk
    & "$tools/apksigner.bat" sign --ks "$HOME/.android/debug.keystore" --ks-pass pass:android trial.apk
} finally {
    Pop-Location
}
