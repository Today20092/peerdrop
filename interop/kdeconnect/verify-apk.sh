#!/usr/bin/env bash
# Supply a destination outside the checkout. Run on a Linux Actions runner with the Android SDK.
set -euo pipefail
trap 'echo "APK verification failed on line $LINENO" >&2' ERR
export LC_ALL=C
dest=$(realpath "$1")
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
cd "$tmp"
repo=https://f-droid.org/repo
pkg=org.kde.kdeconnect_tp
apk=${pkg}_13708.apk
fetch() {
  curl --proto '=https' --proto-redir '=https' -fsSL --retry 2 --max-time 100 "$repo/$1" -o "$1"
}

# F-Droid's repository certificate, published in Release Channels and Signing Keys.
repo_cert=43238d512c1e5eb2d6569f4a3afbf5523418b82e0a3ed1552770abb9a9c9ccab
fetch entry.jar
jarsigner -verify -verbose entry.jar > verification
grep -Eq '^ *sm *[0-9]+ .* entry.json *$' verification
grep -q 'jar verified' verification
cert=$(keytool -printcert -jarfile entry.jar | awk '/SHA256:/ {print $2}' | tr -d ':' | tr A-F a-f)
test "$cert" = "$repo_cert"
echo "F-Droid entry signature and repository certificate verified"
index=$(unzip -p entry.jar entry.json | jq -er '.index.sha256')
fetch index-v2.json
echo "$index  index-v2.json" | sha256sum -c -
jq -e --arg pkg "$pkg" --arg name "/$apk" '
  .packages[$pkg].versions[] | select(.file.name == $name and
  .manifest.versionCode == 13708 and .manifest.versionName == "1.37.8")
' index-v2.json > release
digest=$(jq -er '.file.sha256' release)
signer=$(jq -er '.manifest.signer.sha256 | select(length == 1) | .[0]' release)
fetch "$apk"
echo "$digest  $apk" | sha256sum -c -
tool=$(find "$ANDROID_HOME/build-tools" -name apksigner | sort -V | tail -1)
"$tool" verify --print-certs "$apk" > certs
test "$(awk '/certificate SHA-256 digest:/ {print $NF}' certs)" = "$signer"
echo "Verified $pkg 1.37.8 (13708) SHA-256 $digest signer $signer"
cp "$apk" "$dest"
