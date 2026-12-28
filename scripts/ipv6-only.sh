#!/usr/bin/env bash
# Send over IPv6 with an HTTP proxy in the environment. No route to the host.
# Requires Bash, iproute2, unshare with user namespaces, nsenter and coreutils.
# Usage: bash scripts/ipv6-only.sh path/to/peerdrop
set -euo pipefail
umask 077
if [[ $# == 1 ]]; then
    exec unshare --user --map-root-user --net -- bash "$0" "$(realpath "$1")" "$(readlink /proc/self/ns/net)"
fi
[[ $# == 2 && $(readlink /proc/self/ns/net) != "$2" && -z $(ip -o link show up) ]]
peer=$1
room=$(mktemp -d /tmp/peerdrop-ipv6.XXXXXXXX)
cd "$room"
trap 'kill $(jobs -pr) 2>/dev/null || true; wait || true; rm -rf -- "$room"' EXIT
unshare --net -- bash -c 'touch ready; exec sleep 150' &
other=$!
for _ in {1..100}; do [[ -f ready ]] && break; sleep .05; done
[[ -f ready && $(readlink /proc/$other/ns/net) != "$(readlink /proc/self/ns/net)" ]]
there() { nsenter -t "$other" --net -- "$@"; }
ip link add veth-a type veth peer name veth-b netns "$other"
ip -6 addr add fd50::2/64 dev veth-a nodad
there ip -6 addr add fd50::3/64 dev veth-b nodad
ip link set veth-a up
there ip link set veth-b up
[[ -z $(ip -o -4 addr) && -z $(there ip -o -4 addr) ]]
[[ -z $(ip -4 route show table all) && -z $(there ip -4 route show table all) ]]
ip -6 route get fd50::3
there ip -6 route get fd50::2

# An HTTP proxy request would start a TCP connection. Both
# namespaces are fresh. Even a refused connection counts in ActiveOpens.
unset ALL_PROXY all_proxy NO_PROXY no_proxy
export HTTP_PROXY='http://[fd50::3]:8181' HTTPS_PROXY='http://[fd50::3]:8181'
export http_proxy="$HTTP_PROXY" https_proxy="$HTTPS_PROXY"
opens() { "$@" awk '/^Tcp:/ && $6 ~ /^[0-9]+$/ {print $6}' /proc/net/snmp; }
"$peer" --version
for policy in local_only direct_only; do
    mkdir "$room/$policy"
    cd "$room/$policy"
    mkdir inbox
    head -c 1048579 /dev/urandom > payload
    there timeout 45s "$peer" --home receiver serve --route-policy "$policy" --once --timeout 40s >events 2>serve-error &
    service=$!
    for _ in {1..160}; do grep -q '"ready"' events && break; sleep .05; done
    grep -q '"ready"' events
    there "$peer" --home receiver token create --into "$PWD/inbox" --uses 1 --link-file ticket >grant 2>grant-error
    timeout 35s "$peer" --home sender send --route-policy "$policy" --attempts 1 --timeout 30s --to ticket payload >sent 2>send-error
    wait "$service"
    grep -Fq '"ok":true' sent
    grep -Fq '"state":"arrived"' sent
    grep -Fq '"protocol":2' sent
    grep -Fq '"direct":"[fd50::3]:' sent
    cmp payload inbox/payload
    sender_opens=$(opens)
    receiver_opens=$(opens there)
    echo "$policy v2 arrived directly at fd50::3, 1048579 bytes. TCP opens $sender_opens and $receiver_opens."
    [[ $sender_opens == 0 && $receiver_opens == 0 ]]
done
