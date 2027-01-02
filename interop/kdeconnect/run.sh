#!/usr/bin/env bash
# run.sh EXAMPLE [SECONDS]: the crate's `files` example against the real KDE Connect, each in its own
# container on a network of their own. Never prints a code. SECONDS: how long to let one question about
# a file wait, to see how long KDE Connect holds a file.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
example=$(realpath "$1")
hold=${2:-0}
name=kdeconnect-$$
image=$(docker build -q "$here")
work=$(mktemp -d)
chmod 755 "$work"
keep=
finish() {
  docker rm -f "$name-kde" "$name-us" >/dev/null 2>&1 || true
  docker network rm "$name" >/dev/null 2>&1 || true
  [ -z "$keep" ] || kill "$keep" 2>/dev/null || true
  rm -rf -- "$work"
}
trap finish EXIT

mkdir "$work/inbox" "$work/out"
chmod 777 "$work/inbox"
# What goes each way: one of several blocks, one empty, one small.
head -c 5000000 /dev/urandom > "$work/out/ours.bin"
: > "$work/out/ours-empty"
echo small > "$work/out/ours small.txt"
mkdir "$work/kde"
head -c 5000000 /dev/urandom > "$work/kde/theirs.bin"
: > "$work/kde/theirs-empty"
echo small > "$work/kde/theirs small.txt"
chmod -R a+rX "$work/out" "$work/kde"

docker network create --internal "$name" >/dev/null
docker run -d --name "$name-kde" --network "$name" -v "$here:/here:ro" -v "$work/kde:/files:ro" "$image" \
  timeout 600 bash -c 'dbus-daemon --session --fork --address="$DBUS_SESSION_BUS_ADDRESS"; exec kdeconnectd' >/dev/null
sleep 4
mkfifo "$work/answers"
sleep 600 > "$work/answers" &
keep=$!
docker run --rm -i --name "$name-us" --network "$name" -v "$example:/files-example:ro" \
  -v "$work/inbox:/inbox" -v "$work/out:/out:ro" "$image" timeout 600 stdbuf -oL /files-example /inbox \
  /out/ours.bin /out/ours-empty "/out/ours small.txt" < "$work/answers" > "$work/log" 2>&1 &

kde() { docker exec "$name-kde" "$@"; }
count() { grep -c "$1" "$work/log" || true; }
fail() {
  echo "FAIL $1"
  sed 's/show [0-9A-F]*/show CODE/' "$work/log"
  docker logs "$name-kde" 2>&1 | tail -20
  exit 1
}
# Waits until the line was there N times.
wait_for() {
  for _ in $(seq 300); do
    [ "$(count "$1")" -lt "$2" ] || return 0
    sleep 0.2
  done
  fail "nothing says: $1"
}
# Hands KDE Connect files as one batch.
share() {
  local all
  all=$(printf ',file:///files/%s' "$@")
  kde dbus-send --session --print-reply --dest=org.kde.kdeconnect "/modules/kdeconnect/devices/$id/share" \
    org.kde.kdeconnect.device.share.shareUrls "array:string:${all:1}" >/dev/null
}

wait_for 'connected: .*paired: false' 1
echo "PASS found each other by broadcast"
id=$(kde kdeconnect-cli -l --id-only 2>/dev/null | head -1)

asked=0
for answer in n y; do
  asked=$((asked + 1))
  kde kdeconnect-cli -d "$id" --pair >/dev/null 2>&1 &
  wait_for 'Does its screen show' "$asked"
  ours=$(grep -o 'show [0-9A-F]*' "$work/log" | tail -1 | cut -d' ' -f2)
  theirs=$(kde bash /here/code.sh "$id")
  [ -n "$ours" ] && [ "${theirs^^}" = "$ours" ] || fail "the codes differ"
  echo "$answer" > "$work/answers"
  sleep 2
  paired=$(kde kdeconnect-cli -a --id-only 2>/dev/null | grep -c "$id" || true)
  [ "$answer$paired" = n0 ] || [ "$answer$paired" = y1 ] || fail "answered $answer, KDE Connect says paired=$paired"
  echo "PASS same code on both sides, answered $answer"
done

wait_for '^sent: ' 1
grep -q '^sent: \[Unconfirmed, Unconfirmed, Unconfirmed\], error: None' "$work/log" || fail "the send"
for file in "$work"/out/*; do
  kde cat "Downloads/$(basename "$file")" | cmp - "$file" || fail "$(basename "$file") differs there"
done
echo "PASS three files to KDE Connect, all equal"

share theirs.bin
wait_for 'wants to send' 1
echo n > "$work/answers"
sleep 3
[ -z "$(find "$work/inbox" -type f)" ] || fail "a file after a no"
echo "PASS nothing was saved after a no"

# It offers nothing after an empty file of its own, so that one is last.
share theirs.bin 'theirs%20small.txt' theirs-empty
wait_for 'wants to send' 2
sleep "$hold"
echo y > "$work/answers"
wait_for '^received: ' 1
grep '^It says' "$work/log" | tail -1
grep -q '^received: 3 saved, error: None' "$work/log" || fail "the receive, answered after $hold s"
for file in "$work"/kde/*; do
  cmp "$work/inbox/$(basename "$file")" "$file" || fail "$(basename "$file") differs here"
done
[ "$(count 'wants to send')" = 2 ] || fail "more than one question for a batch"
echo "PASS three files from KDE Connect with one question, answered after $hold s, all equal"

kde kdeconnect-cli -d "$id" --unpair >/dev/null 2>&1
wait_for '^unpaired' 1
echo "PASS KDE Connect ended the pairing"
