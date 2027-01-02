#!/usr/bin/env bash
# Pair by a code when a VPN on the phone also routes the home network (#615).
# The device that opens then gets no answer out, so `pair open` has to say so, and
# `--route-policy local_only` or opening on the other device has to work.
# Requires Bash, iproute2, unshare, nsenter, jq, Python 3 and /dev/net/tun. Run on
# Linux with unprivileged user namespaces or as root on a disposable runner.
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
# shellcheck disable=SC2046
trap 'pkill -f -- "--home $room" || true; kill $(jobs -pr) 2>/dev/null || true; wait || true; rm -rf -- "$room"' EXIT
unshare --net -- bash -c 'touch ready; exec sleep 900' &
other=$!
until_true() {
    for _ in {1..100}; do if "$@"; then return; fi; sleep .05; done
    return 1
}
until_true test -f ready
[[ $(readlink /proc/$other/ns/net) != "$(readlink /proc/self/ns/net)" ]]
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

# A real tunnel, as a VPN has it: a network card in its place would count as a local
# network (docs/commands.md, "Choose which routes a transfer may use").
python3 - "$other" <<'PY' &
import ctypes, fcntl, os, select, struct, sys

def tunnel(name):
    end = os.open("/dev/net/tun", os.O_RDWR)
    fcntl.ioctl(end, 0x400454CA, struct.pack("16sH22x", name, 0x1001))  # TUNSETIFF, no header
    return end

here = tunnel(b"vpn")
libc = ctypes.CDLL(None, use_errno=True)
if libc.setns(os.open(f"/proc/{sys.argv[1]}/ns/net", os.O_RDONLY), 0x40000000):
    raise OSError(ctypes.get_errno(), "setns")
there = tunnel(b"tun")
to = {here: there, there: here}
while True:
    for end in select.select(list(to), [], [])[0]:
        try:
            os.write(to[end], os.read(end, 65536))
        except OSError:
            pass  # That side is not up yet.
PY
until_true ip link show vpn >/dev/null 2>&1
until_true computer ip link show tun >/dev/null 2>&1
ip addr add 10.77.0.1/32 dev vpn
ip link set vpn up
computer ip link set tun up
# As with WireGuard, the computer takes from the tunnel only what comes from the
# phone's tunnel address: its strict reverse path filter drops the rest.
computer ip route add 10.77.0.1/32 dev tun
sysctl -qw net.ipv4.conf.{all,wifi,vpn}.rp_filter=0
computer sysctl -qw net.ipv4.conf.{all,lan}.rp_filter=0 net.ipv4.conf.tun.rp_filter=1

# As Android and Tailscale do it: a table that is asked before the usual one. A
# packet that is kept to `wifi` doesn't match there.
vpn_to() {
    while ip rule del pref 100 2>/dev/null; do :; done
    ip route flush table 52 2>/dev/null || true
    if [[ -n $1 ]]; then
        ip route add "$1" dev vpn table 52
        ip rule add pref 100 from all lookup 52
    fi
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

failed=0
check() {
    if [[ $2 == "$3" ]]; then echo "ok    $1"; else echo "FAIL  $1: $2, not $3"; failed=1; fi
}

# Opens a pairing on `$1`, in the folder of the case `$2`, with more flags.
opens() {
    local side=$1 dir=$room/$2
    shift 2
    mkdir "$dir"; cd "$dir"
    : >open  # `event` may read it before the job below has made it.
    "$side" timeout 60 "$peer" --home "$dir/a" pair open --experimental-code --name opener --timeout 50s "$@" >open 2>open-error &
}

closes() {
    pkill -f -- "--home $PWD/" || true
    cd "$room"
}

# Whether `pair open` says that a VPN takes over the network. `--local` only saves
# the wait for a relay, which nobody here reaches.
warns() {
    opens phone "$1" --local "${@:3}"
    check "$1" "$(event open ready '| any(.warnings[]?; .reason == "vpn_takes_over")' || tail -n 1 open-error)" "$2"
    closes
}

pairs() {
    local opener=$1 joiner=$2 id start
    opens "$opener" "$3" "${@:4}"
    event open code code >code
    start=$EPOCHREALTIME
    "$joiner" timeout 50 "$peer" --home "$PWD/b" pair join --experimental-code code --name joiner --timeout 40s >./join 2>join-error &
    local joining=$!
    if id=$(event join asked id); then
        "$joiner" "$peer" --home "$PWD/b" approve "$id" >/dev/null
        if id=$(event open asked id); then "$opener" "$peer" --home "$PWD/a" approve "$id" >/dev/null; fi
    fi
    wait "$joining" || true
    check "$3, $(awk "BEGIN {printf \"%.1f\", $EPOCHREALTIME - $start}") s" \
        "$(event join ended 'reason // "paired"' || tail -n 1 join-error)" paired
    closes
}

"$peer" --version
vpn_to ""
warns "no VPN: no warning" false
pairs phone computer "no VPN: the phone opens"
pairs computer phone "no VPN: the computer opens"
vpn_to 10.99.0.0/16
warns "a VPN to elsewhere: no warning" false
vpn_to 192.168.77.0/24
echo "      the phone's way to the computer: $(ip route get 192.168.77.3 | head -n 1)"
warns "a VPN over the home network: a warning" true
warns "a VPN over the home network, local_only: no warning" false --route-policy local_only
for n in $(seq "${LOCAL_ONLY_RUNS:-3}"); do
    pairs phone computer "a VPN over the home network: the phone opens with local_only, $n" --route-policy local_only
done
pairs computer phone "a VPN over the home network: the computer opens"
vpn_to ""
ip link add wifi2 type dummy
ip addr add 192.168.77.4/24 dev wifi2
ip link set wifi2 up
warns "two cards in one network: no warning" false
ip link del wifi2
ip link set vpn down
ip link set wifi down
warns "no network: no warning" false

[[ $failed == 0 ]] && echo "all pairings beside a VPN passed"
exit "$failed"
