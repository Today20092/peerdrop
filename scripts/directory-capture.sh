#!/usr/bin/env bash
# Checks on the wire that a route policy comes before the directory of a group
# (v2 §11.12): tcpdump records all that a device sends, DNS too, from before its
# program starts.
#
# It runs in a network of its own that leads nowhere, and changes nothing on this
# computer. Needs Linux, root and tcpdump.
# Usage: sudo unshare --net --mount bash scripts/directory-capture.sh path/to/meet
# That is an example of the crate `peerdrop`, built with unstable-rendezvous.
set -euo pipefail
meet="$(realpath "$1")"
[ "$(ip -o link | wc -l)" = 1 ] || { echo "run this with unshare --net --mount" >&2; exit 2; }
room="$(mktemp -d)"
trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf "$room"' EXIT
cd "$room"
failed=0
lan=192.168.60

mount --make-rprivate /
# Questions for a name leave by this network, and not by a service of the system.
mount -t tmpfs none /run
echo "nameserver 1.1.1.1" > resolv.conf
mkdir -p "$(dirname "$(readlink -m /etc/resolv.conf)")"
touch "$(readlink -m /etc/resolv.conf)"
mount --bind resolv.conf "$(readlink -m /etc/resolv.conf)"
sysctl -qw net.ipv6.conf.all.disable_ipv6=1 net.ipv6.conf.default.disable_ipv6=1
ip link set lo up
ip link add eth0 type dummy
ip addr add $lan.2/24 dev eth0
ip link set eth0 up
ip route add default via $lan.1

head -c 32 /dev/urandom | od -An -vtx1 | tr -d ' \n' > group.secret
: > none.pem
away="ip and not (dst net $lan.0/24 or dst net 224.0.0.0/4 or dst host 255.255.255.255)"

check() { # what condition...
    if "${@:2}"; then echo "ok    $1"; else echo "FAIL  $1"; failed=1; fi
}
packets() { tcpdump -nr "$1.pcap" "$2" 2>/dev/null | wc -l; }
ask() { # name policy host side: what the program sends
    echo "{\"url\":\"https://$3:7443/\",\"access\":\"group.secret\",\"ca\":\"none.pem\",\"policy\":\"$2\"}" > "$1.json"
    tcpdump -i eth0 -Q out -U -s 128 -w - > "$1.pcap" 2> "$1.log" &
    until grep -q "listening on" "$1.log"; do sleep 0.05; done
    if [ "$4" = look ]; then
        echo "1-2-3-able-able-able" | timeout 40 "$meet" "$1.json" look > "$1.out" 2>&1 || true
    else
        echo new | timeout 40 "$meet" "$1.json" show "$1.home" > "$1.out" 2>&1 || true
    fi
    sleep 0.5
    kill -INT %% && wait %% || true
}

for side in look show; do
    for host in meet.example 9.9.9.9; do
        name="local-$host-$side"
        ask "$name" local_only "$host" "$side"
        out="$(packets "$name" "$away")"
        check "local_only, $side at $host: $out packets left, DNS included" [ "$out" = 0 ]
        check "local_only, $side at $host: it says why" grep -Eq "route policy|NotAllowed" "$name.out"
    done
    ask "private-name-$side" private_only meet.example "$side"
    out="$(packets "private-name-$side" "$away")"
    check "private_only without a DNS server, $side by name: $out packets left" [ "$out" = 0 ]
    check "private_only, $side by name: it says why" grep -Eq "DNS server|NoDns" "private-name-$side.out"
done
ask private-address private_only 9.9.9.9 look
check "private_only, by address: it asks the directory" [ "$(packets private-address "dst host 9.9.9.9 and tcp port 7443")" -gt 0 ]
check "private_only, by address: nothing else left, DNS included" [ "$(packets private-address "$away and not dst host 9.9.9.9")" = 0 ]
ask direct direct_only meet.example look
check "control: direct_only asks the system's DNS, and the capture sees it" [ "$(packets direct "$away and port 53")" -gt 0 ]

[ $failed = 0 ] && echo "all directory checks passed"
exit $failed
