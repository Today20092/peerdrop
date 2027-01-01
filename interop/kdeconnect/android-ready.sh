#!/usr/bin/env bash
# Staging only, for a fresh KVM emulator on a disposable Actions runner. No UI automation.
set -euo pipefail
test "${GITHUB_ACTIONS:-}" = true
test -c /dev/kvm
test "$(adb devices | awk 'NR > 1 && NF {print $1}')" = emulator-5554
export ANDROID_SERIAL=emulator-5554
test "$(adb shell getprop ro.kernel.qemu | tr -d '\r')" = 1
echo "Android $(adb shell getprop ro.build.version.release)"
root=$PWD
umask 077
work=$(mktemp -d "$RUNNER_TEMP/kde.XXXXXX")
trap 'adb emu redir del udp:21716 >/dev/null || true; rm -rf -- "$work"' EXIT
bash verify-apk.sh "$work/kde.apk"
adb install "$work/kde.apk"
adb emu redir add udp:21716:1716 | grep -q OK
cd "$work"
export TRIAL_ID=$(openssl rand -hex 16)
export TRIAL_EMULATOR=1
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj "/O=KDE/OU=KDE Connect/CN=$TRIAL_ID" \
  -keyout key.pem -out cert.pem 2>/dev/null
size=65553
case $1 in
  large-send|large-receive) size=52428800 ;;
  deny-pair|deny-file|cut|batch|send|receive) ;;
  *) exit 2 ;;
esac
for name in rust.bin two.bin three.bin kde.bin; do head -c "$size" /dev/urandom > "$name"; done
adb push kde.bin /sdcard/Download/kde.bin >/dev/null
# A separate driver must compare the private expected-key before creating verified.
echo "UI driver working directory: $work"
timeout 180 "$root/target/release/kdeconnect-trial" "$1"
case $1 in
  receive|large-receive) test "$(sha256sum < kde.bin)" = "$(sha256sum < received)" ;;
  deny-file) test ! -e received ;;
  send|large-send|batch)
    files=(rust.bin)
    if [[ $1 == batch ]]; then files+=(two.bin three.bin); fi
    for name in "${files[@]}"; do
      adb pull "/sdcard/Download/$name" saved >/dev/null
      test "$(sha256sum < saved)" = "$(sha256sum < "$name")"
    done ;;
  cut) adb shell test ! -e /sdcard/Download/rust.bin ;;
esac
