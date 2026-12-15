#!/usr/bin/env bash
# Checks how two devices find and reach each other without the internet
# (PeerDrop v2 §9.1, §10.2), also where multicast is blocked.
#
# Two network namespaces, a and b, share 192.168.50.0/24 and fd50::/64, whose
# router leads nowhere, and have a VPN-like tunnel 10.9.0.0/24 between them.
# Needs Linux, root, and ip and iptables.
# Usage: scripts/nearby-check.sh path/to/peerdrop
set -euo pipefail
peerdrop="$(realpath "$1")"
room="$(mktemp -d)"
cd "$room"
failed=0

cleanup() {
    for ns in a b; do
        ip netns pids $ns 2>/dev/null | xargs -r kill 2>/dev/null || true
        ip netns del $ns 2>/dev/null || true
        rm -rf /etc/netns/$ns
    done
    ip link del br-near 2>/dev/null || true
    rm -rf "$room"
}
trap cleanup EXIT

ip link add br-near type bridge mcast_snooping 0
ip addr add 192.168.50.1/24 dev br-near
ip link set br-near up
n=2
for ns in a b; do
    ip netns add $ns
    ip link add near-$ns type veth peer name eth0 netns $ns
    ip link set near-$ns master br-near up
    mkdir -p /etc/netns/$ns
    : > /etc/netns/$ns/resolv.conf
    printf '127.0.0.1 localhost\n192.168.50.3 b.test\n' > /etc/netns/$ns/hosts
    ip netns exec $ns sysctl -qw net.ipv6.conf.all.disable_ipv6=0 net.ipv6.conf.eth0.accept_dad=0
    ip -n $ns link set lo up
    ip -n $ns addr add 192.168.50.$n/24 dev eth0
    ip -n $ns addr add fd50::$n/64 dev eth0
    ip -n $ns link set eth0 up
    ip -n $ns route add default via 192.168.50.1
    n=$((n + 1))
done
ip -n a tunnel add vpn0 mode ipip local 192.168.50.2 remote 192.168.50.3
ip -n a addr add 10.9.0.2/24 dev vpn0
ip -n a link set vpn0 up
ip -n b tunnel add vpn0 mode ipip local 192.168.50.3 remote 192.168.50.2
ip -n b addr add 10.9.0.3/24 dev vpn0
ip -n b link set vpn0 up
# What leaves the bridge for anywhere else is dropped.
iptables -I FORWARD -i br-near ! -o br-near -j DROP 2>/dev/null || true

a() { ip netns exec a env PEERDROP_HOME="$room/home-a" "$peerdrop" "$@"; }
b() { ip netns exec b env PEERDROP_HOME="$room/home-b" "$peerdrop" "$@"; }
check() { # what condition...
    if "${@:2}"; then echo "ok    $1"; else echo "FAIL  $1"; failed=1; fi
}
drop() { # family destination protocol: in both namespaces
    for ns in a b; do ip netns exec $ns "$1" -A OUTPUT -d "$2" ${3:+-p "$3"} -j DROP; done
}
asked() { grep -c '"asked"' serve.log || true; }
arrives() { # what, then the options of `send`
    head -c 100000 /dev/urandom > "$1"
    local before=$(asked)
    (
        until [ "$(asked)" -gt "$before" ]; do sleep 0.1; done
        b approve "$(grep '"asked"' serve.log | tail -1 | sed 's/.*"id":"\([^"]*\)".*/\1/')" > /dev/null
    ) &
    local person=$!
    a send "$1" "${@:2}" --attempts 1 --timeout 40s > "$1.out" 2>&1 || cat "$1.out"
    kill $person 2>/dev/null || true
    check "$1 arrives" cmp -s "$1" "b-inbox/$1"
}

b serve --inbox b-inbox --name "b here" > serve.log 2>serve.err &
until grep -q '"ready"' serve.log; do sleep 0.1; done
id="$(grep '"ready"' serve.log | sed 's/.*"peer":"\([^"]*\)".*/\1/')"
port="$(grep '"ready"' serve.log | grep -oE '192\.168\.50\.3(:|%3A)[0-9]+' | grep -oE '[0-9]+$')"

echo "== with multicast"
a discover > found.json
cat found.json
check "b appears once, on IPv4, IPv6 and a VPN" [ "$(grep -o "$id" found.json | wc -l)" = 1 ]
check "b says its name over v2" grep -q '"b here"' found.json
arrives by-id --to "$id" --local

echo "== without multicast"
drop iptables 224.0.0.0/4
drop ip6tables ff02::fb
a discover > none.json
check "nobody is found" [ "$(grep -c "$id" none.json || true)" = 0 ]
echo "peerdrop://v2/$id?m=push&a=192.168.50.3:$port" > by-ipv4.link
arrives by-ipv4 --to by-ipv4.link --protocol 2 --local
echo "peerdrop://v2/$id?m=push&h=b.test:$port" > by-name.link
arrives by-name --to by-name.link --protocol 2

echo "== only the VPN is left"
drop iptables 192.168.50.0/24 udp
drop ip6tables ::/0 udp
for protocol in 1 2; do
    echo "peerdrop://v$protocol/$id?m=push&a=10.9.0.3:$port" > vpn.link
    a send by-id --to vpn.link --protocol $protocol \
        --local --attempts 1 --timeout 40s > "vpn-$protocol.out" 2>&1 || true
    cat "vpn-$protocol.out"
    check "v$protocol: a stranger on the VPN is refused" grep -q '"unauthorized"' "vpn-$protocol.out"
done

[ $failed = 0 ] && echo "all nearby checks passed"
exit $failed
