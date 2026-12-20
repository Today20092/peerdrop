#!/usr/bin/env bash
# Measures relays from this machine, as docs/benchmarks/relay.md says. Every step has a
# time limit. A relay's address is never printed: results name it by its place in the list.
#
#   scripts/relay-speed.sh [--page]
#
# RELAY     a relay that runs elsewhere, such as http://203.0.113.7:7443/ (optional)
# PLAIN     a file of 64 MiB on that relay's host, for a plain download (optional)
# PUBLIC    a public relay [default: https://use1-1.relay.n0.iroh.link./]
# --page    also the web page in Chromium, which needs the page built in target/web
set -u
cd "$(dirname "$0")/.."
target="${CARGO_TARGET_DIR:-target}"
tool="$target/release/examples/web"
program="$target/release/peerdrop"
public="${PUBLIC:-https://use1-1.relay.n0.iroh.link./}"
page=""
[ "${1:-}" = "--page" ] && page=1

native() { # NAME URL MIB SECONDS
  local out
  if out=$(timeout "$4" "$tool" relay-speed "$2" "$3" 2>/dev/null | tail -n 1) && [ -n "$out" ]; then
    echo "$1 native $3 MiB: $out"
  else
    echo "$1 native $3 MiB: not done in $4 s"
  fi
}

browser() { # NAME [URL]
  [ -n "$page" ] || return 0
  local out="${TMPDIR:-/tmp}/relay-speed-$$.json"
  if (cd interop/python && timeout 600 uv run --frozen python -m browser.bench_relay "../../$target/web" "../../$tool" \
      --mib 64 --runs 3 --storage opfs ${2:+--relay "$2"}) > "$out" 2>/dev/null; then
    echo "$1 page: $(python3 -c 'import json,sys; r=json.load(open(sys.argv[1])); r.pop("bundle",None); r.pop("relay",None); print(json.dumps(r))' "$out")"
  else
    echo "$1 page: failed, or not done in 600 s"
  fi
  rm -f "$out"
}

# 1. The command's own relay, on this machine, without limits.
home=$(mktemp -d)
"$program" --home "$home" relay run --address 127.0.0.1 --insecure-http --bind 127.0.0.1 --port 0 \
  --no-port-mapping --device-rate none --total-rate none --cap none > "$home/out" 2>/dev/null &
relay=$!
for _ in $(seq 50); do grep -q '"ready"' "$home/out" 2>/dev/null && break; sleep 0.2; done
local_url=$(python3 -c 'import json,sys; print(json.loads(open(sys.argv[1]).readline())["url"])' "$home/out")
for _ in 1 2 3; do native "loopback, peerdrop relay" "$local_url" 64 120; done
browser "loopback, peerdrop relay" "$local_url"
sleep 6 # the relay writes down what it carried every 5 s
"$program" --home "$home" relay status | python3 -c 'import json,sys; s=json.load(sys.stdin); print("loopback, peerdrop relay counted", s.get("bytes"), "bytes")'
"$program" --home "$home" relay stop > /dev/null
wait "$relay" 2>/dev/null
rm -rf "$home"

# 2. iroh's relay as the tests use it, on this machine.
browser "loopback, iroh relay"

# 3. A relay elsewhere, and a plain download from its host.
if [ -n "${RELAY:-}" ]; then
  if [ -n "${PLAIN:-}" ]; then
    for _ in 1 2 3; do
      curl -sf -m 300 -o /dev/null -w 'elsewhere plain download: %{size_download} bytes in %{time_total} s, connect %{time_connect} s\n' "$PLAIN" \
        || echo "elsewhere plain download: failed, or not done in 300 s"
    done
  fi
  # Is it a relay of this program, with a certificate a browser trusts, as its entry says?
  timeout 60 "$program" --home "$(mktemp -d)" relay check "$RELAY" 2>/dev/null \
    | python3 -c 'import json,sys; r=json.loads(sys.stdin.readline() or "{}"); print("elsewhere relay check:", {k: r[k] for k in ("ok", "reason", "reached_by", "carries") if k in r})' \
    || echo "elsewhere relay check: no answer in 60 s"
  for mib in 64 64 64 256; do native "elsewhere" "$RELAY" "$mib" 600; done
  browser "elsewhere" "$RELAY"
fi

# 4. The public relay.
for _ in 1 2 3; do curl -s -m 10 -o /dev/null -w 'public connect: %{time_connect} s\n' "$public"; done
native "public" "$public" 8 240
for _ in 1 2; do native "public" "$public" 64 240; done
browser "public" "$public"
