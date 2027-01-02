#!/usr/bin/env bash
# Pair by a code when a VPN on the phone also routes the home network (#615).
# Requires Bash, iproute2, unshare, nsenter, jq and coreutils. Run on Linux with
# unprivileged user namespaces or as root on a disposable runner.
# Usage: bash scripts/vpn-pairing.sh path/to/peerdrop
set -euo pipefail
umask 077
if [[ $# == 1 ]]; then
    flags=()
    if (( EUID != 0 )); then flags=(--user --map-root-user); fi
    exec unshare "${flags[@]}" --net -- bash "$0" "$(realpath "$1")" "$(readlink /proc/self/ns/net)"
fi
[[ $# == 2 && $(readlink /proc/self/ns/net) != "$2" && -z $(ip -o link show up) ]]
peer=$1
room=$(mktemp -d /tmp/peerdrop-vpn.XXXXXXXX)
cd "$room"
trap 'kill $(jobs -pr) 2>/dev/null || true; wait || true; rm -rf -- "$room"' EXIT
unshare --net -- bash -c 'touch ready; exec sleep 600' &
other=$!
for _ in {1..100}; do [[ -f ready ]] && break; sleep .05; done
[[ -f ready && $(readlink /proc/$other/ns/net) != "$(readlink /proc/self/ns/net)" ]]
phone() { "$@"; }
computer() { nsenter -t "$other" --net -- "$@"; }

ip link add wifi type veth peer name lan netns "$other"
ip addr add 192.168.77.2/24 dev wifi
computer ip addr add 192.168.77.3/24 dev lan
for side in phone computer; do "$side" ip link set lo up; done
ip link set wifi up
computer ip link set lan up
ip route add default via 192.168.77.1
computer ip route add default via 192.168.77.1

# As Android and Tailscale do it: a table that is asked before the usual one. Every
# packet of it ends in the tunnel. One that is kept to `wifi` doesn't match there.
# As with WireGuard, the computer takes from the tunnel only what comes from the
# phone's tunnel address: its strict reverse path filter drops the rest.
ip link add vpn type veth peer name tun netns "$other"
ip addr add 10.77.0.1/32 dev vpn
ip link set vpn up
computer ip link set tun up
computer ip route add 10.77.0.1/32 dev tun
sysctl -qw net.ipv4.conf.{all,wifi,vpn}.rp_filter=0
computer sysctl -qw net.ipv4.conf.{all,lan}.rp_filter=0 net.ipv4.conf.tun.rp_filter=1
ip route add 192.168.77.0/24 dev vpn table 52
vpn() {
    while ip rule del pref 100 2>/dev/null; do :; done
    if [[ $1 == on ]]; then ip rule add pref 100 from all lookup 52; fi
}

# Waits for an event in a file of JSON lines, and prints one field of it.
event() {
    local file=$1 name=$2 field=$3 line
    for _ in {1..600}; do
        line=$(jq -Rrc --arg e "$name" "fromjson? | select(.event == \$e) | .$field" "$file" | head -n 1)
        if [[ -n $line ]]; then printf '%s\n' "$line"; return; fi
        if jq -Rre 'fromjson? | select(.event == "ended")' "$file" >/dev/null; then return 1; fi
        sleep .05
    done
    return 1
}

pair() {
    local opens=$1 joins=$2 dir=$room/$3 code id start
    mkdir "$dir"; cd "$dir"
    "$opens" timeout 60 "$peer" --home "$dir/a" pair open --experimental-code --name opener --timeout 50s >open 2>open-error &
    code=$(event open code code)
    printf '%s' "$code" >code
    start=$EPOCHREALTIME
    "$joins" timeout 50 "$peer" --home "$dir/b" pair join --experimental-code code --name joiner --timeout 40s >./join 2>join-error &
    if id=$(event join asked id); then
        "$joins" "$peer" --home "$dir/b" approve "$id" >/dev/null
        if id=$(event open asked id); then "$opens" "$peer" --home "$dir/a" approve "$id" >/dev/null; fi
    fi
    wait %"$(jobs | sed -n 's/^\[\([0-9]*\)\].*pair join.*/\1/p')" || true
    printf '%s: %s in %.1f s\n' "$3" "$(event join ended 'reason // "paired"' || tail -n 1 join-error)" \
        "$(awk "BEGIN {print $EPOCHREALTIME - $start}")"
    result=$(event join ended ok || echo none)
    pkill -f -- "--home $dir" || true
}

"$peer" --version
failed=0
for state in off on; do
    vpn "$state"
    echo "VPN $state: $(ip route get 192.168.77.3 | head -n 1)"
    for who in "phone computer" "computer phone"; do
        # shellcheck disable=SC2086
        pair $who "vpn-$state-${who% *}-opens"
        [[ $result == true ]] || failed=1
    done
done
exit "$failed"
