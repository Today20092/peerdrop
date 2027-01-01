#!/usr/bin/env bash
# Exercise the route check offline. This script also stands in for both examples.
set -eu
if (( $# )); then
    case $2 in
        listen)
            echo "$$" > "$PEERDROP_HOME/listener"
            echo '{"link":"invitation"}'
            exec sleep 30 ;;
        with)
            [[ $scenario != pairing ]] || exit 1
            echo '{"paired":"ab"}' ;;
        keep)
            echo '{"id":"ab","outcome":"saved"}'
            exec sleep 30 ;;
        choose)
            printf '{"id":"%064d","link":"&r=https://test.relay.n0.iroh.link./"}\n' 1
            if [[ $scenario == lost ]]; then exec sleep 30; fi
            echo '{"given_to":"ab"}' ;;
        meet|status)
            if [[ $* == *--local* || $scenario == outage || $scenario == relay ]]; then
                if [[ $scenario == stale && $1 == recipient ]]; then exit 0; fi
                echo "the other peer did not answer in time" >&2
                exit 1
            fi
            echo '{"holders":["ab"],"outcome":"saved"}' ;;
        send) echo '{"placement":"held"}' ;;
        receive)
            mkdir -p recipient/in
            cp file.bin recipient/in/
            if [[ $scenario == corrupt ]]; then echo x >> recipient/in/file.bin; fi
            echo '{"received":true}' ;;
        *) exit 2 ;;
    esac
    exit 0
fi

export PEERDROP_HOME
PEERDROP_HOME=$(mktemp -d)
trap 'rm -rf "${PEERDROP_HOME:?}"' EXIT
curl() {
    if [[ $scenario == relay && ${!#} != https://test.relay.n0.iroh.link/ping ]]; then
        printf 200
    else
        printf 503
    fi
}
sleep() { command sleep 0.02; }
export -f curl sleep

check() {
    local status=0 listener
    scenario=$1 bash "$(dirname "$0")/hold-lookup.sh" "$0" "$0" > "$PEERDROP_HOME/log" 2>&1 || status=$?
    listener=$(cat "$PEERDROP_HOME/listener")
    if [[ $1 == pairing ]] && kill -0 "$listener" 2>/dev/null; then
        kill "$listener"
        echo "$1 left the pairing listener running" >&2
        exit 1
    fi
    if [[ $status != "$2" ]] || ! grep -q "$3" "$PEERDROP_HOME/log"; then
        echo "$1 exited $status, expected $2 and '$3'" >&2
        cat "$PEERDROP_HOME/log" >&2
        exit 1
    fi
}
check corrupt 1 'the received file'
check stale 1 'worked without the lookup'
check lost 1 'the permission at the recipient'
check pairing 1 'pairing holder and sender'
check outage 75 OUTSIDE
check relay 75 "OUTSIDE: n0's relay"
check success 0 PASSED
