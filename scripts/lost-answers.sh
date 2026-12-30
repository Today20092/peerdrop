#!/usr/bin/env bash
# Send to a peer at two addresses, where its answers from the faster one get lost
# (#358). Its policy routing sends them into a second network, as a VPN does that
# also has a route to the local network. The other address works both ways.
# Requires Bash, iproute2 with tc, unshare, nsenter and coreutils. Run as root on
# a disposable runner, or in a container without a network.
# Usage: unshare --net bash scripts/lost-answers.sh path/to/peerdrop
set -euo pipefail
umask 077
[[ $# == 1 && -z $(ip -o link show up) ]]
peer=$(realpath "$1")
room=$(mktemp -d /tmp/peerdrop-lost.XXXXXXXX)
cd "$room"
trap 'kill $(jobs -pr) 2>/dev/null || true; wait || true; rm -rf -- "$room"' EXIT
unshare --net -- bash -c 'touch ready; exec sleep 150' &
other=$!
for _ in {1..100}; do [[ -f ready ]] && break; sleep .05; done
[[ -f ready && $(readlink /proc/$other/ns/net) != "$(readlink /proc/self/ns/net)" ]]
there() { nsenter -t "$other" --net -- "$@"; }

ip link set lo up
there ip link set lo up
for card in lan:10.1.0 vpn:100.64.0; do
    name=${card%:*} net=${card#*:}
    ip link add "$name" type veth peer name "$name" netns "$other"
    ip addr add "$net.1/24" dev "$name"
    there ip addr add "$net.2/24" dev "$name"
    ip link set "$name" up
    there ip link set "$name" up
done
# The local network is the faster one, so its first packet arrives first.
tc qdisc add dev vpn root netem delay 5ms
# Nobody has the address of this router: what goes there is lost.
there ip route add 10.1.0.0/24 via 100.64.0.9 dev vpn table 100
there ip rule add pref 100 to 10.1.0.0/24 lookup 100
there ip route get 10.1.0.1 | grep -q 'dev vpn'

mkdir inbox
head -c 1048579 /dev/urandom > payload
there "$peer" --home receiver serve --port 7000 > events 2> serve-error &
for _ in {1..160}; do grep -q '"ready"' events && break; sleep .05; done
there "$peer" --home receiver token create --into "$room/inbox" --link-file ticket > grant

# The link with these addresses alone.
to() {
    local ticket hints='' ip
    ticket=$(<ticket)
    for ip in "$@"; do hints+="&a=$ip%3A7000"; done
    echo "${ticket%%\?*}?m=push$hints#${ticket##*#}"
}
send() {
    local name=$1
    shift
    cp payload "$name"
    to "$@" > "$name.link"
    timeout 45s "$peer" --home "home-$name" send "$name" --to "$name.link" --attempts 1 --timeout 20s > "$name.sent" 2>&1
}
if send lost 10.1.0.2; then
    echo "FAIL  the answers were not lost, so this proves nothing"
    exit 1
fi
grep -q '"reason":"timeout"' lost.sent
send works 100.64.0.2
cmp payload inbox/works
send both 10.1.0.2 100.64.0.2 || { cat both.sent; echo "FAIL  the address that works was not enough"; exit 1; }
cmp payload inbox/both
echo "ok    arrived by the address that works, beside one whose answers get lost"
