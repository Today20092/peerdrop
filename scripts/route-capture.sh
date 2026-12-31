#!/usr/bin/env bash
# Checks the route policies of PeerDrop v2 (§5) on the wire: tcpdump records
# all that leaves two devices, from before their programs start.
#
# Two network namespaces, a and b, share the network 192.168.50.0/24, whose
# router leads to the internet, and have a VPN-like tunnel 10.9.0.0/24 between
# them. Needs Linux, root, and ip, iptables, tcpdump and internet access: the
# controls with `auto` use n0's public relays.
# Usage: scripts/route-capture.sh path/to/peerdrop path/to/private-servers
# The second one is an example of the crate `peerdrop`.
set -euo pipefail
peerdrop="$(realpath "$1")"
private_servers="$(realpath "$2")"
room="$(mktemp -d)"
cd "$room"
lan=192.168.50
failed=0

cleanup() {
    kill $(jobs -p) 2>/dev/null || true
    for ns in a b; do
        ip netns pids $ns 2>/dev/null | xargs -r kill 2>/dev/null || true
        ip netns del $ns 2>/dev/null || true
    done
    ip link del br-pd 2>/dev/null || true
    iptables -D FORWARD ! -i br-pd -o br-pd -j DROP 2>/dev/null || true
    iptables -t nat -D POSTROUTING -s $lan.0/24 ! -d $lan.0/24 -j MASQUERADE 2>/dev/null || true
    rm -rf "$room"
}
trap cleanup EXIT

ip link add br-pd type bridge
ip addr add $lan.1/24 dev br-pd
ip link set br-pd up
sysctl -qw net.ipv4.ip_forward=1
iptables -t nat -A POSTROUTING -s $lan.0/24 ! -d $lan.0/24 -j MASQUERADE
iptables -P FORWARD ACCEPT
n=2
for ns in a b; do
    ip netns add $ns
    ip link add veth-$ns type veth peer name eth0 netns $ns
    ip link set veth-$ns master br-pd up
    mkdir -p /etc/netns/$ns
    # Outside, so that a question for a name counts as leaving.
    echo "nameserver 1.1.1.1" > /etc/netns/$ns/resolv.conf
    ip netns exec $ns sysctl -qw net.ipv6.conf.all.disable_ipv6=1
    ip -n $ns link set lo up
    ip -n $ns addr add $lan.$n/24 dev eth0
    ip -n $ns link set eth0 up
    ip -n $ns route add default via $lan.1
    n=$((n + 1))
done
ip -n a tunnel add vpn0 mode ipip local $lan.2 remote $lan.3
ip -n a addr add 10.9.0.2/24 dev vpn0
ip -n a link set vpn0 up
ip -n b tunnel add vpn0 mode ipip local $lan.3 remote $lan.2
ip -n b addr add 10.9.0.3/24 dev vpn0
ip -n b link set vpn0 up

a() { ip netns exec a env PEERDROP_HOME="$room/home-a" "$peerdrop" "$@"; }
b() { ip netns exec b env PEERDROP_HOME="$room/home-b" "$peerdrop" "$@"; }

# What left a or b: not for the local network, or through the tunnel.
away="(ip and not (dst net $lan.0/24 or dst net 224.0.0.0/4 or dst host 255.255.255.255))"
outside="(ip proto 4) or $away"
# The bytes that left for the internet, as sent: only headers are in the file.
# The tunnel is a direct way, and goes to the other device's local address.
bytes_away() {
    tcpdump -nqr "$1" "$away" 2>/dev/null | awk '{ n += $NF } END { print n + 0 }'
}
asked_for_a_relay() { tcpdump -nr "$1" "$away and port 53" 2>/dev/null | grep -q '? .*relay'; }
packets_out() { tcpdump -nr "$1" "$outside" 2>/dev/null | wc -l; }

capture() { # name
    for ns in a b; do
        # Open the output before tcpdump drops privileges in the private temp directory.
        ip netns exec $ns tcpdump -i eth0 -Q out -U -s 128 -w - >"$1-$ns.pcap" 2>"$1-$ns.log" &
        local pid=$!
        until grep -q "listening on" "$1-$ns.log" 2>/dev/null; do
            kill -0 "$pid" 2>/dev/null || { cat "$1-$ns.log" >&2; exit 1; }
            sleep 0.05
        done
    done
}
# Nothing comes in from the internet, while what leaves is still seen. Relays go
# on for a while to send to the closed port of an earlier `auto`. The system
# answers that with ICMP errors, which are not from the program under test.
quiet() { # on|off
    iptables "$([ "$1" = on ] && echo -I || echo -D)" FORWARD ! -i br-pd -o br-pd -j DROP
}
stop_capture() {
    sleep 1
    for ns in a b; do
        ip netns pids $ns | xargs -r -n1 sh -c 'grep -q tcpdump /proc/$0/comm && kill -INT $0' || true
    done
    sleep 0.5
}
not() { ! "$@"; }
check() { # what condition...
    if "${@:2}"; then echo "ok    $1"; else echo "FAIL  $1"; failed=1; fi
}

block() { # up|down: the direct way between a and b, also by the router
    for pair in "a 3" "b 2"; do
        set -- "$1" $pair
        ip netns exec "$2" iptables "$([ "$1" = down ] && echo -A || echo -D)" OUTPUT -d "$lan.$3" -j DROP
        ip netns exec "$2" iptables "$([ "$1" = down ] && echo -A || echo -D)" OUTPUT -d "10.9.0.$3" -j DROP
    done
}

serve() { # log policy options...: b takes every offer into b-inbox
    rm -rf b-inbox b-token b.secret home-b home-a
    b serve --route-policy "${@:2}" --inbox b-inbox > "$1" 2>/dev/null &
    until grep -q '"ready"' "$1"; do sleep 0.1; done
    (
        until grep -q '"asked"' "$1"; do sleep 0.1; done
        id="$(grep '"asked"' "$1" | head -1 | sed 's/.*"id":"\([^"]*\)".*/\1/')"
        b approve "$id" > /dev/null
    ) &
    b token create --into b-token --link-file b.secret > /dev/null
    sed 's/#.*//' b.secret | tr -d '\n' > b.link
}
stop_serve() {
    ip netns pids b | xargs -r -n1 sh -c 'grep -q peerdrop /proc/$0/comm && kill $0' || true
    sleep 0.5
}

head -c 1000000 /dev/urandom > small
head -c 200000000 /dev/urandom > big

echo "== control: auto is seen"
capture auto
serve auto.log auto
a send small --to b.link --protocol 2 > auto.out 2>/dev/null || cat auto.out
stop_serve; stop_capture
check "auto: the file arrived" cmp -s small b-inbox/small
check "auto: the capture sees a leave the network" [ "$(packets_out auto-a.pcap)" -gt 0 ]
check "auto: the capture sees b leave the network" [ "$(packets_out auto-b.pcap)" -gt 0 ]

echo "== local_only"
quiet on
capture local
serve local.log local_only
a send small --to b.link --protocol 2 --route-policy local_only > local.out 2>/dev/null || cat local.out
# A link that leads off the network, with a relay.
peer="$(sed 's/?.*//' b.link)"
echo "$peer?m=push&r=https%3A%2F%2Fuse1-1.relay.n0.iroh.link.%2F&a=1.1.1.1%3A4000&a=10.9.0.3%3A4000" > away.link
a send small --to away.link --protocol 2 --route-policy local_only --attempts 1 > away.out 2>/dev/null || true
sleep 3
stop_serve; stop_capture
check "local_only: the file arrived" cmp -s small b-inbox/small
check "local_only: the link away from here leads nowhere" grep -q '"no_route"' away.out
for ns in a b; do
    out="$(packets_out local-$ns.pcap)"
    check "local_only: $ns sent $out packets outside, DNS and VPN included" [ "$out" = 0 ]
done

echo "== local_only answers nobody from outside"
capture stranger
serve stranger.log local_only
port="$(sed -E 's/.*a=192\.168\.50\.3(:|%3A)([0-9]+).*/\2/' b.link)"
# The router puts an outside address on what a sends to b's own address.
iptables -t nat -I POSTROUTING -s $lan.2 -m conntrack --ctorigdst 192.0.2.3 -j SNAT --to-source 198.51.100.7
iptables -t nat -I PREROUTING -d 192.0.2.3 -j DNAT --to-destination $lan.3
echo "$(sed 's/?.*//' b.link)?m=push&a=192.0.2.3%3A$port" > stranger.link
a send small --to stranger.link --protocol 2 --local --attempts 1 --timeout 15s > stranger.out 2>/dev/null || true
stop_serve; stop_capture
seen="$(iptables -t nat -L PREROUTING -v -n | awk '/192.0.2.3/ {print $1; exit}')"
iptables -t nat -D POSTROUTING -s $lan.2 -m conntrack --ctorigdst 192.0.2.3 -j SNAT --to-source 198.51.100.7
iptables -t nat -D PREROUTING -d 192.0.2.3 -j DNAT --to-destination $lan.3
check "local_only: the stranger knocked" [ "$seen" -gt 0 ]
out="$(packets_out stranger-b.pcap)"
# Keep the zero-packet assertion. Distinguish transport replies from kernel
# errors without printing packet contents, addresses or link data.
for kind in udp icmp tcp; do
    count="$(tcpdump -nr stranger-b.pcap "($outside) and $kind" 2>/dev/null | wc -l)"
    echo "local_only: $count outgoing $kind packets"
done
check "local_only: b sent $out packets back" [ "$out" = 0 ]
quiet off

# The room taken, not the length: a file that comes in ranges is long at once.
arrived() { du -s --block-size=1 b-inbox 2>/dev/null | cut -f1 || echo 0; }
# What a retry did, when its check failed. The reply also holds an id and names,
# so only these fields of it. The trace holds no name or address by design.
# An unfinished file of full length came in ranges. Then only a digest of the
# file lets the retry go on, and it has 2 s for that, before `offered`.
explain_retry() { # name ms length-before room-before
    echo "      the retry took $2 ms: $(grep -oE '"(ok|state|reason|resumed_bytes)":[^,}]*' "$1.again" | paste -sd' ')"
    echo "      of $(stat -c %s big) bytes, the unfinished file had a length of $3 and took $4 on the disk"
    echo "      $(sed -nE '/"progress"/d; s/^\{"at_ms":([0-9]+),"event":"([a-z_]+)".*/\2 at \1 ms/p' "$1.trace" 2>/dev/null | head -30 | paste -sd,)"
}
interrupted() { # name policy-of-a policy-of-b: blocks the direct way in the middle of big
    capture "$1"
    serve "$1.log" "$3"
    a send big --to b.link --protocol 2 --route-policy "$2" --attempts 1 --timeout 60s > "$1.out" 2>/dev/null &
    local sending=$!
    until [ "$(arrived)" -gt 20000000 ]; do
        kill -0 $sending 2>/dev/null || { cat "$1.out"; echo "FAIL  $1: it never began"; exit 1; }
        sleep 0.02
    done
    block down
    wait $sending || true
    sleep 2
    block up
    part="$(find b-inbox -type f -size +1M | head -1)"
    early="$([ -e b-inbox/big ] && echo yes || true)"
    stop_capture
    if [ "$1" != relay ]; then
        # The direct way is back: the rest arrives, and makes no second copy.
        (
            until [ "$(grep -c '"asked"' "$1.log")" -gt 1 ]; do sleep 0.1; done
            b approve "$(grep '"asked"' "$1.log" | tail -1 | sed 's/.*"id":"\([^"]*\)".*/\1/')" > /dev/null
        ) &
        local long="$(stat -c %s "$part" 2>/dev/null || echo 0)" room_before="$(arrived)" began="$(date +%s%3N)"
        a retry "$(sed 's/.*"id":"\([^"]*\)".*/\1/' "$1.out")" --trace-out "$1.trace" > "$1.again" 2>/dev/null || cat "$1.again"
        local took=$(($(date +%s%3N) - began))
        check "$1: back on the direct way the file arrives" cmp -s big b-inbox/big
        check "$1: with what was there before" grep -q '"resumed_bytes"' "$1.again"
        grep -q '"resumed_bytes"' "$1.again" || explain_retry "$1" "$took" "$long" "$room_before"
        check "$1: and once" [ "$(find b-inbox -type f | wc -l)" = 1 ]
    fi
    stop_serve
    sent="$(bytes_away "$1-a.pcap")"
    echo "      a sent $sent bytes to the internet, b $(bytes_away "$1-b.pcap")"
}

# Over a relay, or by the router's public address, which looks the same from here.
echo "== control: auto goes on by the internet"
interrupted relay auto auto
echo "      a ended with $(grep -oE '"(ok|reason|last_problem)":[^,}]*' relay.out | paste -sd' ')"
check "auto: the capture sees the file leave the network" [ "$sent" -gt 2000000 ]
check "auto: the capture sees that a looks for relays" asked_for_a_relay relay-a.pcap

for pair in "direct_only direct_only" "auto direct_only" "direct_only auto" "local_only local_only"; do
    set -- $pair
    echo "== $1 to $2, and the direct way goes"
    [ "$1" != local_only ] || quiet on
    interrupted "$1-$2" "$1" "$2"
    [ "$1" != local_only ] || quiet off
    # Looking for the other device takes some: `auto` to `direct_only` sent
    # 65-75 kB in 50 runs with iroh 1.6, and 93-100 kB in 5 with 1.7, whose
    # handshakes are larger. The file has 200 MB, and in the control at least
    # 2.2 MB of it left, mostly over 180 MB. So a leak still shows.
    check "$1 to $2: nothing of the file took a relay" [ "$sent" -lt 300000 ]
    for side in "a $1" "b $2"; do
        case "$side" in
            *direct_only) check "$1 to $2: ${side% *} looked for no relay" not asked_for_a_relay "$1-$2-${side% *}.pcap" ;;
            *local_only) check "$1 to $2: ${side% *} sent nothing outside" [ "$(packets_out "$1-$2-${side% *}.pcap")" = 0 ] ;;
        esac
    done
    check "$1 to $2: the file did not arrive" [ -z "$early" ]
    check "$1 to $2: the unfinished file stayed" [ -n "$part" ]
done

# A relay, a pkarr and a DNS server on the router, which counts as the local
# network: whatever else a or b calls, DNS and n0's servers too, is "outside".
servers() {
    "$private_servers" $lan.1 4443 ca.pem > servers.log &
    servers=$!
    until grep -q dns servers.log; do sleep 0.1; done
}
stop_servers() { kill $servers; wait $servers 2>/dev/null || true; }
packets_away() { tcpdump -nr "$1" "$away" 2>/dev/null | wc -l; }
silent() { # name
    for ns in a b; do
        local out="$(packets_away "$1-$ns.pcap")"
        # What kind they are, without contents or addresses.
        for kind in udp icmp tcp; do
            [ "$out" = 0 ] || echo "      $(tcpdump -nr "$1-$ns.pcap" "$away and $kind" 2>/dev/null | wc -l) were $kind"
        done
        check "$1: $ns sent $out packets to anyone else, DNS included" [ "$out" = 0 ]
    done
}
by_name="--relay https://relay.example:4443/ --lookup dns://$lan.1:4446"
private="--ca ca.pem --lookup http://$lan.1:4445/pkarr $by_name"
sends() { # out file options...
    a send "$2" --attempts 1 --route-policy private_only "${@:3}" > "$1" 2>/dev/null
}

echo "== private_only goes over its own relay"
quiet on
block down
capture private
servers
serve private.log private_only $private
# The other device's id and a token are all that a knows; the direct way is
# blocked. v2 asks for a token from far away.
sed -i 's/?[^#]*#/?m=push#/' b.secret
sleep 3
sends private.out small --to b.secret --protocol 2 $private || cat private.out
check "private_only: the file arrived" cmp -s small b-token/small
check "private_only: it says which relay" grep -q '"path":{"relay":"https://relay.example:4443/"}' private.out
stop_serve; stop_capture
silent private
block up

echo "== private_only goes on over its own relay, and then that goes too"
until_arrived() { # bytes
    until [ "$(arrived)" -gt "$1" ]; do
        kill -0 $sending 2>/dev/null || { cat cut.out; echo "FAIL  cut: it ended before $1 bytes"; exit 1; }
        sleep 0.02
    done
}
capture cut
serve cut.log private_only $private
sleep 3
sends cut.out big --to b.link --protocol 2 --timeout 90s $private &
sending=$!
until_arrived 20000000
block down
sleep 1
over=$(($(arrived) + 5000000))
until_arrived $over
echo "ok    private_only: the file goes on over the private relay"
stop_servers
wait $sending || true
check "private_only: the file did not arrive" [ ! -e b-inbox/big ]
check "private_only: it failed" grep -q '"ok":false' cut.out

echo "== private_only, and no server of its own answers"
sends down.out small --to b.link --protocol 2 $private || true
check "private_only: no way was found" grep -q '"no_route"' down.out
sleep 3
stop_serve; stop_capture
silent cut
block up
quiet off

[ $failed = 0 ] && echo "all route checks passed"
exit $failed
