#!/bin/sh
# Standalone local integration check using the host's packaged CLI.
set -eu
temp=$(mktemp -d)
trap 'rm -rf "$temp"' EXIT
base=$(dirname "$0")
"$base/build.sh" "$1" "$temp" 127.0.0.1 127.0.0.1
printf '\n\n' | "$temp/PeerDrop Receiver.exe" > "$temp/log" &
pid=$!
trap 'kill "$pid" 2>/dev/null || true; cat "$temp/log"; rm -rf "$temp"' EXIT
case "${SUITE:-smoke}" in
    quick) set -- "$1" --quick ;;
    extended) set -- "$1" --base "${2:?reference CLI required}" ;;
    smoke) set -- "$1" ;;
    *) exit 2 ;;
esac
python3 "$base/../portable_send.py" 127.0.0.1 "$@"
wait "$pid"
grep -q 'All files verified' "$temp/log"
