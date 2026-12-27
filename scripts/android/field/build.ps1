# Build the arm64 release command with cargo ndk first; see README.md.
param(
    [Parameter(Mandatory)] [string] $Output,
    [Parameter(Mandatory)] [string] $Operator, # HOST:PORT of field.py on the VPN
    [string] $Megabytes = "500",
    [ValidateSet("arm64-v8a", "x86_64")] [string] $Abi = "arm64-v8a",
    [string] $Sdk = "$env:LOCALAPPDATA/Android/Sdk"
)
$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true
$tools = "$Sdk/build-tools/36.0.0"
$android = "$Sdk/platforms/android-36/android.jar"
$target = (cargo metadata --format-version 1 --no-deps --manifest-path "$PSScriptRoot/../../../Cargo.toml" |
    ConvertFrom-Json).target_directory
$triple = if ($Abi -eq "x86_64") { "x86_64" } else { "aarch64" }
$native = "$Sdk/ndk/28.2.13676358/toolchains/llvm/prebuilt/windows-x86_64/bin"
New-Item -ItemType Directory "$Output/lib/$Abi", "$Output/assets" | Out-Null
Push-Location $Output
try {
    Set-Content -Path assets/operator -Value $Operator
    Set-Content -Path assets/megabytes -Value $Megabytes
    & "$native/llvm-strip.exe" -o lib/$Abi/libpeerdrop.so "$target/$triple-linux-android/release/peerdrop"
    javac --release 11 -classpath $android -d classes "$PSScriptRoot/Field.java"
    $classes = (Get-ChildItem -Recurse classes -Filter *.class).FullName
    & "$tools/d8.bat" --release --lib $android --min-api 33 $classes
    & "$tools/aapt.exe" package -f -M "$PSScriptRoot/AndroidManifest.xml" -A assets -I $android --min-sdk-version 33 --target-sdk-version 36 -F base.apk
    & "$tools/aapt.exe" add base.apk classes.dex lib/$Abi/libpeerdrop.so
    & "$tools/zipalign.exe" -P 16 -f 4 base.apk field.apk
    & "$tools/apksigner.bat" sign --ks "$HOME/.android/debug.keystore" --ks-pass pass:android field.apk
    & "$tools/apksigner.bat" verify field.apk
} finally {
    Pop-Location
}
