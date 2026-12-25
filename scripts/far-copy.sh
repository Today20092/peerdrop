#!/usr/bin/env bash
# Checks that the first copy of one large file is not held to one stream on a
# long way (docs/benchmarks/long-distance.md).
#
# One stream holds 2 MiB for each round trip, so at 100 ms it can never bring
# 200 MiB in under 10 s. With several it takes about 4 s.
# Needs Linux, tc, and root in a network namespace of its own:
#   sudo unshare --net scripts/far-copy.sh path/to/peerdrop
set -euo pipefail
peerdrop="$(realpath "$1")"
room="$(mktemp -d)"
cd "$room"
trap 'kill $(jobs -p) 2>/dev/null || true; tc qdisc del dev lo root 2>/dev/null || true; rm -rf "$room"' EXIT

ip link set lo up
# Without another address, a peer has none to put in its link.
ip addr add 192.168.77.1/24 dev lo
head -c 200M /dev/urandom > big.bin
PEERDROP_HOME="$room/b" "$peerdrop" serve --local --inbox in > serve.log &
for _ in $(seq 200); do
    grep -q '"ready"' serve.log && break
    sleep 0.05
done
PEERDROP_HOME="$room/b" "$peerdrop" token create --into in --link-file link > /dev/null
tc qdisc replace dev lo root netem limit 100000 delay 50ms

best=999999
for round in 1 2 3; do
    from=$(date +%s%N)
    PEERDROP_HOME="$room/a$round" "$peerdrop" send big.bin --to link --local --attempts 1 > send.log
    ms=$((($(date +%s%N) - from) / 1000000))
    echo "round $round: $ms ms"
    if [ $ms -lt $best ]; then best=$ms; fi
done
copies=0
while read -r file; do
    cmp big.bin "$file"
    copies=$((copies + 1))
done < <(find in -name '*.bin')
[ $copies -gt 0 ] || { echo "FAIL  nothing arrived"; exit 1; }
if [ $best -ge 10000 ]; then
    echo "FAIL  200 MiB took $best ms at 100 ms: no faster than one stream"
    exit 1
fi
echo "ok    200 MiB in $best ms at 100 ms"
