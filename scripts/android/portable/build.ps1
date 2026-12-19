# Build the arm64 release command with cargo ndk first; see README.md.
param(
    [string] $Output = "$PSScriptRoot/out",
    [string] $Sdk = "$env:LOCALAPPDATA/Android/Sdk"
)
$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true
$tools = "$Sdk/build-tools/36.0.0"
$android = "$Sdk/platforms/android-36/android.jar"
$target = (cargo metadata --format-version 1 --no-deps --manifest-path "$PSScriptRoot/../../../Cargo.toml" |
    ConvertFrom-Json).target_directory
$native = "$Sdk/ndk/28.2.13676358/toolchains/llvm/prebuilt/windows-x86_64/bin"
if (Test-Path "$Output/work") { throw "Choose an empty output directory." }
New-Item -Force -ItemType Directory "$Output/work/lib/arm64-v8a", "$Output/work/host" | Out-Null
$Output = (Resolve-Path $Output).Path
Push-Location "$Output/work"
try {
    javac -d host "$PSScriptRoot/Gate.java"
    java -ea -cp host io.peerdrop.portable.Gate inbox
    & "$native/llvm-strip.exe" -o lib/arm64-v8a/libpeerdrop.so "$target/aarch64-linux-android/release/peerdrop"
    javac --release 8 -classpath $android -d classes "$PSScriptRoot/Gate.java" "$PSScriptRoot/Portable.java"
    $classes = (Get-ChildItem -Recurse classes -Filter *.class).FullName
    & "$tools/d8.bat" --release --lib $android --min-api 28 $classes
    & "$tools/aapt.exe" package -f -M "$PSScriptRoot/AndroidManifest.xml" -I $android --min-sdk-version 28 --target-sdk-version 36 -F base.apk
    & "$tools/aapt.exe" add base.apk classes.dex lib/arm64-v8a/libpeerdrop.so
    & "$tools/zipalign.exe" -P 16 -f 4 base.apk ../peerdrop-portable.apk
    & "$tools/apksigner.bat" sign --ks "$HOME/.android/debug.keystore" --ks-pass pass:android ../peerdrop-portable.apk
    & "$tools/apksigner.bat" verify ../peerdrop-portable.apk
    & "$tools/zipalign.exe" -c -P 16 4 ../peerdrop-portable.apk
} finally {
    Pop-Location
}
Remove-Item -Recurse -Force "$Output/work", "$Output/peerdrop-portable.apk.idsig" -ErrorAction SilentlyContinue
Get-FileHash "$Output/peerdrop-portable.apk" | Format-List Path, Hash
