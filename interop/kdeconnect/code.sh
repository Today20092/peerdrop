#!/usr/bin/env bash
# code.sh DEVICE: prints the code that KDE Connect shows for a pairing, over its D-Bus.
set -euo pipefail
device=/modules/kdeconnect/devices/$1
bus=(dbus-send --session --print-reply --reply-timeout=2000 --dest=org.kde.kdeconnect "$device")
api=org.kde.kdeconnect.device
interface=$("${bus[@]}" org.freedesktop.DBus.Introspectable.Introspect)
for name in verificationKey pairingKey verificationCode; do
  grep -qi "name=.${name}." <<< "$interface" || continue
  if grep -qi "property.*name=.${name}." <<< "$interface"; then
    reported=$("${bus[@]}" org.freedesktop.DBus.Properties.Get "string:$api" "string:$name")
  else
    reported=$("${bus[@]}" "$api.$name")
  fi
  sed -n 's/.*string "\(.*\)"$/\1/p' <<< "$reported" | head -1
  exit
done
exit 1
