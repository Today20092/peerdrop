#!/usr/bin/env bash
# From this directory on a Linux runner, after cargo build --locked --release.
set -euo pipefail
if [[ $# == 0 ]]; then
  image=$(docker build -q - <<'EOF'
FROM ubuntu:26.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends kdeconnect dbus-x11 xvfb xauth openssl && install -d -o ubuntu /bus
USER ubuntu
WORKDIR /home/ubuntu
EOF
)
  trap 'docker image rm "$image" >/dev/null' EXIT
  docker run --rm --network none "$image" dpkg-query -W kdeconnect
  pids=()
  for case in deny-pair send receive deny-file cut; do
    bash run.sh "$case" "$image" 2>&1 | sed "s/^/[$case] /" &
    pids+=("$!")
  done
  status=0
  for pid in "${pids[@]}"; do wait "$pid" || status=$?; done
  exit "$status"
fi

if [[ $# == 2 ]]; then
  name="trial-$$-$1"
  docker network create --internal "$name" >/dev/null
  trap 'docker rm -f "$name" >/dev/null; docker volume rm "$name" >/dev/null; docker network rm "$name" >/dev/null' EXIT
  # Share the private session bus for kdeconnect-cli. File transfers go over TCP.
  opts=(--network "$name" --env DBUS_SESSION_BUS_ADDRESS=unix:path=/bus/session
        -v "$name:/bus" -v "$PWD:/trial:ro")
  docker run -d --name "$name" --network-alias kde "${opts[@]}" "$2" \
    timeout 70 xvfb-run -a bash /trial/run.sh daemon >/dev/null
  docker run --rm "${opts[@]}" "$2" timeout 45 bash /trial/run.sh "$1" || {
    docker logs "$name"
    docker exec "$name" bash -c 'grep -Eio "invalid|missing|ignored|error|fail(ed|ure)?|identity|pairing|timeout|network|deviceId|deviceName|deviceType|protocolVersion|certificate" daemon.log | sort | uniq -c'
    exit 1
  }
  docker exec "$name" bash /trial/run.sh "check-$1"
  exit
fi

umask 077
export XDG_RUNTIME_DIR=$(mktemp -d)
case $1 in
  daemon)
    mkdir -p Downloads .config
    echo 'XDG_DOWNLOAD_DIR="$HOME/Downloads"' > .config/user-dirs.dirs
    dbus-daemon --session --fork --address="$DBUS_SESSION_BUS_ADDRESS"
    head -c 65553 /dev/urandom > kde.bin
    sha256sum < kde.bin > /bus/kde.sha
    exec kdeconnectd > daemon.log 2>&1 ;;
  check-send)
    test "$(sha256sum < Downloads/rust.bin)" = "$(cat /bus/expected)"
    echo 'SHA-256 matched for 65553 bytes'
    exit ;;
  check-*)
    echo "Download entries: $(find Downloads -type f | wc -l)"
    if [[ -e Downloads/rust.bin ]]; then
      stat -c 'Destination bytes %s' Downloads/rust.bin
      exit 1
    fi
    exit ;;
esac

export QT_QPA_PLATFORM=offscreen
export TRIAL_ID=$(openssl rand -hex 16)
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj "/O=KDE/OU=KDE Connect/CN=$TRIAL_ID" \
  -keyout key.pem -out cert.pem 2>/dev/null
head -c 65553 /dev/urandom > source
sha256sum < source > /bus/expected
touch kde.bin
sleep 2
if [[ $1 == send ]]; then kdeconnect-cli --help | grep -E 'available|id-only|list-devices|--pair|--share'; fi
kdeconnect-cli --list-devices --id-only >/dev/null || echo "No devices yet"
/trial/target/release/kdeconnect-trial "$1"
if [[ $1 == receive ]]; then
  test "$(sha256sum < received)" = "$(cat /bus/kde.sha)"
  echo 'SHA-256 matched for 65553 bytes'
else
  test ! -e received
fi
