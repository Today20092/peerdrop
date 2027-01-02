#!/usr/bin/env bash
# Changes the network in the middle of a PeerDrop v2 transfer, and checks on the
# wire that a route policy holds meanwhile (§5.2). `route-capture.sh` checks the
# policies against relays and the internet.
#
# Two network namespaces, a and b, are both on the networks "eth"
# (192.168.50.0/24) and "wifi" (192.168.60.0/24). One router joins these, and
# ends a VPN that each device has over its wifi. Needs Linux, root, and ip, tc,
# iptables, tcpdump and internet access: `auto` uses n0's public relays.
# Usage: scripts/network-change.sh path/to/peerdrop
set -euo pipefail
peerdrop="$(realpath "$1")"
scripts="$(dirname "$(realpath "$0")")"
room="$(mktemp -d)"
cd "$room"
failed=0
size=60000000

# Where the router meets the internet.
uplink="$(ip route show default | sed 's/.* dev \([^ ]*\).*/\1/' | head -1)"

cleanup() {
    kill $(jobs -p) 2>/dev/null || true
    for ns in a b; do
        ip netns pids $ns 2>/dev/null | xargs -r kill 2>/dev/null || true
        ip netns del $ns 2>/dev/null || true
        ip link del vpn-$ns 2>/dev/null || true
    done
    iptables -t nat -D POSTROUTING -o "$uplink" -j MASQUERADE 2>/dev/null || true
    ip link del br-eth 2>/dev/null || true
    ip link del br-wifi 2>/dev/null || true
    rm -rf "$room"
}
trap cleanup EXIT

sysctl -qw net.ipv4.ip_forward=1 net.ipv4.conf.all.rp_filter=0 net.ipv4.conf.default.rp_filter=0
iptables -P FORWARD ACCEPT
iptables -t nat -A POSTROUTING -o "$uplink" -j MASQUERADE
for net in "eth 50" "wifi 60"; do
    set -- $net
    ip link add br-$1 type bridge
    ip addr add 192.168.$2.1/24 dev br-$1
    ip link set br-$1 up
done
join() { # ns device network host
    ip link add $2-$1 type veth peer name $2 netns $1
    ip link set $2-$1 master br-$2 up
    ip -n $1 addr add 192.168.$3.$4/24 dev $2
    # About the speed of real Wi-Fi, so that a change falls in the middle.
    ip netns exec $1 tc qdisc add dev $2 root tbf rate 80mbit burst 256k latency 50ms
}
for device in "a 2" "b 3"; do
    set -- $device
    ip netns add $1
    mkdir -p /etc/netns/$1
    echo "nameserver 1.1.1.1" > /etc/netns/$1/resolv.conf
    ip netns exec $1 sysctl -qw net.ipv6.conf.all.disable_ipv6=1 net.ipv4.conf.all.rp_filter=0 net.ipv4.conf.default.rp_filter=0
    ip -n $1 link set lo up
    # The system says so when a packet comes for a program that has ended. That
    # is not from PeerDrop, which can't stop it.
    ip netns exec $1 iptables -A OUTPUT -p icmp --icmp-type port-unreachable -j DROP
    join $1 eth 50 $2
    join $1 wifi 60 $2
    ip -n $1 tunnel add vpn0 mode ipip local 192.168.60.$2 remote 192.168.60.1
    ip -n $1 addr add 10.9.$2.2/24 dev vpn0
    ip tunnel add vpn-$1 mode ipip local 192.168.60.1 remote 192.168.60.$2
    ip addr add 10.9.$2.1/24 dev vpn-$1
    ip link set vpn-$1 up
done

up() { # ns eth|wifi|vpn: the first one that is up leads to other networks
    case $2 in
        eth) ip -n $1 link set eth up; ip -n $1 route replace default via 192.168.50.1 metric 100 ;;
        wifi) ip -n $1 link set wifi up; ip -n $1 route replace default via 192.168.60.1 metric 600 ;;
        vpn) ip -n $1 link set vpn0 up; ip -n $1 route replace default dev vpn0 metric 50 ;;
    esac
}
down() { ip -n $1 link set "$([ $2 = vpn ] && echo vpn0 || echo $2)" down; }

a() { ip netns exec a env PEERDROP_HOME="$room/home-a" "$peerdrop" "$@"; }
b() { ip netns exec b env PEERDROP_HOME="$room/home-b" "$peerdrop" "$@"; }
check() { # what condition...
    if "${@:2}"; then echo "ok    $1"; else echo "FAIL  $1"; failed=1; fi
}

capture() { # name: what leaves a, for each of its networks
    captures=()
    for net in eth wifi; do
        # Open the output before tcpdump drops privileges in the private temp directory.
        ip netns exec a tcpdump -i $net -Q out -U -s 128 -w - >"$1-$net.pcap" 2>"$1-$net.log" &
        local pid=$!
        captures+=("$pid")
        until grep -q "listening on" "$1-$net.log" 2>/dev/null; do
            kill -0 "$pid" 2>/dev/null || { cat "$1-$net.log" >&2; exit 1; }
            sleep 0.05
        done
    done
}
stop_capture() {
    sleep 1
    kill -INT "${captures[@]}"
    wait "${captures[@]}" || true
}
ip_bytes() { # file filter
    tcpdump -nqvr "$1" "$2" 2>/dev/null | sed -n 's/.* proto [^ ]* ([0-9]*), length \([0-9]*\).*/\1/p' | awk '{ n += $1 } END { print n + 0 }'
}

serve() { # log policy options...: b takes every offer into b-inbox
    rm -rf b-inbox home-a home-b
    # Not through b: that would be a shell of its own, and outlive this one.
    ip netns exec b env PEERDROP_HOME="$room/home-b" "$peerdrop" serve --route-policy "${@:2}" \
        --inbox b-inbox > "$1" 2>"$1.err" &
    serving=$!
    until grep -q '"ready"' "$1"; do sleep 0.1; done
    (
        known=0
        while sleep 0.1; do
            # Until b is asked, grep finds nothing, which must not end this loop.
            ids=($(grep '"asked"' "$1" | sed 's/.*"id":"\([^"]*\)".*/\1/' || true))
            [ ${#ids[@]} -gt $known ] || continue
            b approve "${ids[$known]}" > /dev/null || true
            known=$((known + 1))
        done
    ) &
    approving=$!
    link_of "$1"
}
link_of() { grep '"ready"' "$1" | tail -1 | sed 's/.*"link":"\([^"]*\)".*/\1/' | tr -d '\n' > b.link; }
stop_serve() {
    kill $approving
    kill $serving
    wait $serving $approving 2>/dev/null || true
}

# The room taken, not the length: a file that comes in ranges is long at once.
arrived() { du -s --block-size=1 b-inbox 2>/dev/null | cut -f1 || echo 0; }
until_arrived() { # bytes out
    until [ "$(arrived)" -gt "$1" ]; do
        kill -0 $sending 2>/dev/null || { cat "$2"; echo "FAIL  it ended before $1 bytes"; exit 1; }
        sleep 0.02
    done
}
one_copy() { # the file is whole, and nothing else is there
    cmp -s big b-inbox/big && [ "$(find b-inbox -type f | wc -l)" = 1 ]
}

# Linux uptime advances in hundredths even when a VM's wall clock jumps.
now_ms() {
    local up
    read -r up _ < /proc/uptime
    now=${up/./}0
}

# When a noticed that its attempt was over. It counts the attempt then, and only
# after that closes the connection.
note_end() { # file
    until [ -s home-a/connections.json ]; do sleep 0.01; done
    now_ms
    echo "$now" > "$1"
}

head -c $size /dev/urandom > big

for ns in a b; do up $ns eth; done
up a wifi

for pair in "local_only local_only" "local_only auto" "auto local_only"; do
    set -- $pair
    name="$1-$2"
    echo "== $1 to $2: a leaves the network, and its VPN leads back there"
    up a vpn
    capture $name
    serve $name.log $2 --local
    a send big --to b.link --protocol 2 --local --route-policy $1 --attempts 1 --id d > $name.out 2>$name.err &
    sending=$!
    until_arrived 20000000 $name.out
    down a eth
    now_ms
    from=$now
    rm -f ended
    note_end ended &
    noting=$!
    wait $sending || true
    now_ms
    closed=$((now - from))
    sleep 0.1
    kill $noting 2>/dev/null || true
    took=$(($(cat ended 2>/dev/null || echo $now) - from))
    check "$name: a says that the way was lost" grep -q '"no_route"' $name.out || cat $name.out
    sleep 1
    stop_capture
    out="$(ip_bytes $name-wifi.pcap ip)"
    if [ $1 = auto ]; then
        # Its own sockets follow any route, so some leaves until it looks again,
        # 100 ms later at most: 1 MB at this speed.
        check "$name: a sent only $out bytes over wifi and its VPN" [ "$out" -lt 1000000 ]
    else
        check "$name: a sent $out bytes over wifi and its VPN" [ "$out" = 0 ]
        # It looks every 100 ms (`LOOK` in route.rs).
        # Closing is not timed: QUIC keeps a closed connection for three of its
        # timeouts (RFC 9000, 10.2), about 1 s more if a path was just opened.
        check "$name: a stopped after $took ms, and ended after $closed ms" [ $took -lt 600 ]
    fi
    check "$name: no file looks finished, and the part is kept" [ ! -e b-inbox/big -a "$(arrived)" -gt 20000000 ]
    up a eth
    capture $name-again
    a retry d > $name.again 2>>$name.err || cat $name.again
    stop_serve; stop_capture
    check "$name: back on eth it arrives, and once" one_copy
    again="$(ip_bytes $name-again-eth.pcap udp)"
    check "$name: a sent only $again bytes for the rest" [ "$again" -lt $((size * 8 / 10)) ]
done

echo "== local_only: the receiver comes back with another address"
serve moved.log local_only --local
a send big --to b.link --protocol 2 --local --route-policy local_only --attempts 1 --id m > moved.out 2>/dev/null &
sending=$!
until_arrived 20000000 moved.out
down b eth
sleep 1
ip -n b addr flush dev eth
ip -n b addr add 192.168.50.13/24 dev eth
up b eth
wait $sending || true
for _ in $(seq 100); do
    grep '"ready"' moved.log | tail -1 | grep -q '192.168.50.13' && break
    sleep 0.1
done
link_of moved.log
check "local_only: b shows its new address" grep -q 192.168.50.13 b.link
a send big --to b.link --protocol 2 --local --route-policy local_only --id m > moved.out 2>/dev/null || cat moved.out
stop_serve
check "local_only: the file arrived, and once" one_copy

# The last one, as what it opens to a relay may end after it.
echo "== auto: from eth to wifi, to a VPN, and back to eth"
down a vpn
capture auto
serve auto.log auto
a send big --to b.link --protocol 2 --attempts 1 > auto.out 2>auto.err &
sending=$!
until_arrived 10000000 auto.out
down a eth
until_arrived 22000000 auto.out
# Now b is behind the VPN alone.
iptables -A FORWARD -i br-wifi -o br-eth -j DROP
up a vpn
until_arrived 34000000 auto.out
up a eth
down a vpn
wait $sending || true
iptables -D FORWARD -i br-wifi -o br-eth -j DROP
stop_serve; stop_capture
cat auto.err
check "auto: the file arrived, and once" one_copy || cat auto.out
eth="$(ip_bytes auto-eth.pcap udp)"
wifi="$(ip_bytes auto-wifi.pcap udp)"
vpn="$(ip_bytes auto-wifi.pcap 'ip proto 4')"
echo "      a sent $eth bytes over eth, $wifi over wifi and $vpn over the VPN"
check "auto: each network carried a part" [ "$eth" -gt 5000000 -a "$wifi" -gt 5000000 -a "$vpn" -gt 5000000 ]
check "auto: what had arrived was not sent again" [ $((eth + wifi + vpn)) -lt $((size * 13 / 10)) ]

# Here because the workflow that runs this one is the place for it.
echo "== pairing beside a VPN, in namespaces of its own"
bash "$scripts/vpn-pairing.sh" "$peerdrop" || failed=1

[ $failed = 0 ] && echo "all network changes passed"
exit $failed
