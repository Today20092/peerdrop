#!/usr/bin/env bash
# From this directory on a Linux runner, after cargo build --release.
set -euo pipefail
if [[ $# == 0 ]]; then
  image=$(docker build -q - <<'EOF'
FROM ubuntu:26.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends kdeconnect dbus-x11 xvfb xauth openssl
USER ubuntu
WORKDIR /home/ubuntu
EOF
)
  trap 'docker image rm "$image" >/dev/null' EXIT
  docker run --rm --network none "$image" dpkg-query -W kdeconnect
  pids=()
  for case in deny-pair send receive deny-file cut; do
    docker run --rm --network none -v "$PWD:/trial:ro" "$image" \
      timeout 45 xvfb-run -a dbus-run-session -- bash /trial/run.sh "$case" \
      2>&1 | sed "s/^/[$case] /" &
    pids+=("$!")
  done
  status=0
  for pid in "${pids[@]}"; do wait "$pid" || status=$?; done
  exit "$status"
fi

test "$(ls /sys/class/net)" = lo
umask 077
export XDG_RUNTIME_DIR=$(mktemp -d)
mkdir -p Downloads .config
echo 'XDG_DOWNLOAD_DIR="$HOME/Downloads"' > .config/user-dirs.dirs
export TRIAL_ID=$(openssl rand -hex 16)
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj "/O=KDE/OU=KDE Connect/CN=$TRIAL_ID" \
  -keyout key.pem -out cert.pem 2>/dev/null
head -c 65553 /dev/urandom > source
cp source kde.bin
daemon=$(dpkg -L kdeconnect | grep '/kdeconnectd$')
"$daemon" > daemon.log 2>&1 &
daemon_pid=$!
trap 'kill "$daemon_pid" 2>/dev/null || true' EXIT
sleep 1
kill -0 "$daemon_pid"
timeout 35 /trial/target/release/kdeconnect-trial "$1"
case $1 in
  send) dest=Downloads/rust.bin ;;
  receive) dest=received ;;
  deny-pair|deny-file|cut)
    test ! -e received && test ! -e Downloads/rust.bin || exit 1
    echo "No finished file, download entries: $(find Downloads -type f | wc -l)"
    exit 0 ;;
esac
test "$(sha256sum < source)" = "$(sha256sum < "$dest")"
echo 'SHA-256 matched for 65553 bytes'
