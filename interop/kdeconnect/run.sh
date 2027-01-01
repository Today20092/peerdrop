#!/usr/bin/env bash
# From this directory on a Linux runner, after cargo build --locked --release.
set -euo pipefail
if [[ $# == 0 ]]; then
  image=$(docker build -q - <<'EOF'
FROM ubuntu:26.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends kdeconnect=25.12.3-0ubuntu1 dbus-x11 xvfb xauth openssl && install -d -o ubuntu /bus
ENV LANG=C.UTF-8
USER ubuntu
WORKDIR /home/ubuntu
EOF
)
  results=$(mktemp -d)
  trap 'docker image rm "$image" >/dev/null; rm -rf -- "$results"' EXIT
  docker run --rm --network none "$image" dpkg-query -W kdeconnect
  run_cases() {
    local case pid
    local pids=()
    for case in "$@"; do
      bash run.sh "$case" "$image" 2>&1 | tee "$results/$case" | sed "s/^/[$case] /" &
      pids+=("$!")
    done
    for pid in "${pids[@]}"; do wait "$pid" || status=$?; done
  }
  status=0
  codes=(code-{1..7} code-rsa)
  run_cases deny-pair send receive deny-file cut "${codes[@]}" reconnect batch large-send large-receive
  # Fresh P-256 keys can all sort on one side. Sample again only for missing coverage.
  if [[ $status == 0 ]] && ! grep -q 'local-smaller$' "$results"/code-*; then
    codes+=(code-{8..13})
    run_cases code-{8..13}
  fi
  matches=$(grep -h '^Unique match ' "$results"/code-* || true)
  test "$(grep -c '^Unique match ' <<< "$matches")" = "${#codes[@]}"
  test "$(cut -d' ' -f3,4 <<< "$matches" | sort -u | wc -l)" = 1
  grep -q 'local-smaller$' <<< "$matches"
  grep -q 'local-larger$' <<< "$matches"
  echo 'All fresh pairs agreed on one rule with both relative key orders'
  exit "$status"
fi

if [[ $# == 2 ]]; then
  name="trial-$$-$1"
  docker network create --internal "$name" >/dev/null
  trap 'docker rm -f "$name" >/dev/null; docker volume rm "$name" >/dev/null; docker network rm "$name" >/dev/null' EXIT
  # Share the private session bus for kdeconnect-cli. File transfers go over TCP.
  opts=(--env "CASE=$1" --network "$name" --env DBUS_SESSION_BUS_ADDRESS=unix:path=/bus/session
        -v "$name:/bus" -v "$PWD:/trial:ro")
  docker run -d --name "$name" --network-alias kde "${opts[@]}" "$2" \
    timeout 105 xvfb-run -a bash /trial/run.sh daemon >/dev/null
  docker run --rm "${opts[@]}" "$2" timeout 85 bash /trial/run.sh "$1" || {
    docker logs "$name"
    docker exec "$name" bash -c 'grep -Eio "invalid|missing|ignored|error|fail(ed|ure)?|identity|pairing|timeout|network|deviceId|deviceName|deviceType|protocolVersion|certificate" daemon.log | sort | uniq -c'
    exit 1
  }
  docker exec "$name" bash /trial/run.sh "check-$1"
  exit
fi

umask 077
export XDG_RUNTIME_DIR=$(mktemp -d)
size=65553
if [[ $CASE == large-* ]]; then size=52428800; fi
case $1 in
  daemon)
    mkdir -p Downloads .config
    echo 'XDG_DOWNLOAD_DIR="$HOME/Downloads"' > .config/user-dirs.dirs
    dbus-daemon --session --fork --address="$DBUS_SESSION_BUS_ADDRESS"
    head -c "$size" /dev/urandom > kde.bin
    sha256sum < kde.bin > /bus/kde.sha
    exec kdeconnectd > daemon.log 2>&1 ;;
  check-send|check-large-send|check-reconnect|check-batch)
    cd Downloads
    sha256sum --status -c /bus/expected
    echo "SHA-256 matched for $(wc -l < /bus/expected) file(s) of $size bytes"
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
key=(rsa:2048)
case $CASE in
  code-[0-9]*) key=(ec -pkeyopt ec_paramgen_curve:prime256v1) ;;
esac
openssl req -x509 -newkey "${key[@]}" -nodes -days 1 -subj "/O=KDE/OU=KDE Connect/CN=$TRIAL_ID" \
  -keyout key.pem -out cert.pem 2>/dev/null
if [[ $CASE == reconnect ]]; then
  openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj "/O=KDE/OU=KDE Connect/CN=$TRIAL_ID" \
    -keyout other-key.pem -out other-cert.pem 2>/dev/null
fi
files=(rust.bin)
if [[ $CASE == batch ]]; then files+=(two.bin three.bin); fi
for name in "${files[@]}"; do head -c "$size" /dev/urandom > "$name"; done
sha256sum "${files[@]}" > /bus/expected
touch kde.bin
sleep 2
/trial/target/release/kdeconnect-trial "${1/code-*/code}"
if [[ $1 == *receive ]]; then
  test "$(sha256sum < received)" = "$(cat /bus/kde.sha)"
  echo "SHA-256 matched for $size bytes"
else
  test ! -e received
fi
