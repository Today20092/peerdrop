#!/usr/bin/env bash
# The private caller captures the return value. Never send it to the job log.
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
    # Accept a single string, including an empty value before a request.
    awk -F'"' '/string "/ {n++; value=$2} END {if (n != 1) exit 1; printf "%s", value}' reported > "$1"
    exit
  fi
done
echo 'No verification value exposed on the device interface'
exit 1
