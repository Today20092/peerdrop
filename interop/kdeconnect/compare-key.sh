#!/usr/bin/env bash
# Read the public device interface during a pending request. Keep both values private.
set -euo pipefail
device=/modules/kdeconnect/devices/$TRIAL_ID
bus=(dbus-send --session --print-reply --reply-timeout=2000 --dest=org.kde.kdeconnect "$device")
api=org.kde.kdeconnect.device
"${bus[@]}" org.freedesktop.DBus.Introspectable.Introspect > interface
for name in verificationKey pairingKey verificationCode; do
  if grep -qi "name=.${name}." interface; then
    if grep -qi "property.*name=.${name}." interface; then
      "${bus[@]}" org.freedesktop.DBus.Properties.Get "string:$api" "string:$name" > reported
    else
      "${bus[@]}" "$api.$name" > reported
    fi
    if grep -Eiq '"[0-9a-f]{8}"' reported; then
      grep -Fqi "\"$(cat expected-key)\"" reported || { echo "Pairing digits differ"; exit 1; }
      echo "Eight pairing digits agree via $name"
      exit
    fi
  fi
done
echo 'No eight-digit pairing value exposed on the device interface'
exit 1
