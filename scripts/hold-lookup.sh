#!/usr/bin/env bash
# Hands a file through a holder (v2 §11.11) between three devices that know
# only each other's ids, so each has to find the other with n0's public lookup.
#
# Every program here starts on a new port, so the address from the pairing leads
# nowhere. The controls prove that: the same id without the lookup must fail.
# Needs bash, curl, python3 and internet access. No root. The identities are new
# and temporary, and n0's service learns their ids and the address of this machine.
#
#   cargo build -p peerdrop --features unstable-hold --example pair --example hold
#   scripts/hold-lookup.sh target/debug/examples/pair target/debug/examples/hold
#   scripts/test-hold-lookup.sh  # check the failure paths offline
#
# Exit: 0 passed, 1 PeerDrop failed, 75 n0's service does not answer, so nothing
# was proved.
set -euo pipefail
pair="$(realpath "$1")"
hold="$(realpath "$2")"
room="$(mktemp -d)"
cd "$room"

cleanup() {
    kill $(jobs -p) 2>/dev/null || true
    wait 2>/dev/null || true
    rm -rf "${room:?}"
}
trap cleanup EXIT

# The status of an HTTP answer, or 000.
http() { curl -s -m 15 -o /dev/null -w '%{http_code}' "$1" || true; }

outside() { # status what
    case $1 in
        000 | 429 | 5??)
            echo "OUTSIDE: $2 answered $1. Nothing is known about PeerDrop."
            exit 75
            ;;
    esac
}

connection_error() { grep -q 'did not answer in time\|the connection was lost' "$1"; }

fail() { # reason [command target]
    echo "FAILED: $1"
    # Only errors. What the programs print holds links.
    tail -n 5 ./*.err 2>/dev/null || true
    # An outage can explain a failed connection, never a wrong result.
    [[ $# == 3 ]] || exit 1
    connection_error "$2.err" || exit 1
    local id name code relay
    id=$(field "$3.out" id)
    outside "$(http https://dns.iroh.link/)" "n0's lookup"
    name=$(python3 -c '
import sys
bits = bin(int("1" + sys.argv[1], 16))[3:] + "0000"
print("".join("ybndrfg8ejkmcpqxot1uwisza345h769"[int(bits[i:i+5], 2)] for i in range(0, 260, 5)))' "$id")
    code=$(http "https://dns.iroh.link/pkarr/$name")
    outside "$code" "n0's lookup"
    echo "n0's lookup answers $code for ${id:0:8} (404: that device did not publish itself)"
    # Probe only the relay that the target printed in its own link.
    relay=$(field "$3.out" link | sed -n 's|.*&r=\(https://[A-Za-z0-9.-]*\)/.*|\1|p')
    if [[ -n $relay ]]; then
        outside "$(http "${relay%.}/ping")" "n0's relay ${relay#https://}"
    fi
    echo "OURS: n0's services answer."
    exit 1
}

said() { # file pattern seconds
    for _ in $(seq $(($3 * 2))); do
        grep -q "$2" "$1" 2>/dev/null && return
        sleep 0.5
    done
    return 1
}
field() { sed -n "s/.*\"$2\":\"\([^\"]*\)\".*/\1/p" "$1" | head -1; }

# Run in this shell so cleanup can stop the listener if pairing fails.
pair_up() { # listener other
    "$pair" "$1" listen qr > pair.out 2> pair.err &
    local listener=$!
    said pair.out '"link"' 20 || { echo "no invitation" >&2; return 1; }
    timeout 60 "$pair" "$2" with "$(field pair.out link)" > paired.out 2>> pair.err || fail "pairing $1 and $2"
    kill $listener
    wait $listener 2>/dev/null || true
}

# An id takes a moment to reach the lookup, so each step gets three tries.
online() { # name target arguments...
    local name=$1 target=$2
    shift 2
    for _ in 1 2 3; do
        timeout 90 "$hold" "$@" > "$name.out" 2> "$name.err" && return
        sleep 5
    done
    fail "$name by id" "$name" "$target"
}

control() { # name arguments...
    local name=$1
    shift
    if timeout 60 "$hold" "$@" --local > "$name.out" 2> "$name.err"; then
        echo "OURS: $name worked without the lookup, so this run would prove nothing"
        exit 1
    fi
    # Not a wrong argument or a pairing that got lost.
    connection_error "$name.err" && return
    echo "OURS: $name failed for another reason:"
    tail -n 5 "$name.err"
    exit 1
}

pair_up holder sender
H=$(field paired.out paired)
pair_up holder recipient
test "$(field paired.out paired)" = "$H"
pair_up sender recipient
S=$(field paired.out paired)
head -c 3145745 /dev/urandom > file.bin

"$hold" holder keep 1000000000 > keep.out 2> keep.err &
said keep.out '"id"' 60 || fail "the start of the holder"
control "the holder from the recipient without the lookup" recipient status "$H"
"$hold" recipient choose "$S" "$H" > choose.out 2> choose.err &
choosing=$!
said choose.out '"id"' 60 || fail "the start of the recipient"
R=$(field choose.out id)

control "the holder without the lookup" sender status "$H"
control "the recipient without the lookup" sender meet "$R"
echo "ok: without the lookup an id leads nowhere"

online meet choose sender meet "$R"
grep -q "\"holders\":\[\"$H\"\]" meet.out || fail "the permission"
said choose.out "\"given_to\":\"$S\"" 30 || fail "the permission at the recipient"
wait $choosing || fail "the permission at the recipient"
echo "ok: the sender found the recipient by its id"

online send keep sender send file.bin "$H" "$R"
grep -q '"placement":"held"' send.out || fail "the hand-over"
echo "ok: the sender found the holder by its id, and may go offline"

"$hold" recipient receive "$H" --yes > receive.out 2> receive.err &
said receive.out '"received":true' 120 || fail "receive by id" receive keep
cmp file.bin recipient/in/file.bin || fail "the received file"
said keep.out '"outcome":"saved"' 30 || fail "the result at the holder"
echo "ok: the recipient found the holder by its id, and has the same file"

online status keep sender status "$H"
grep -q '"outcome":"saved"' status.out || fail "the result at the sender"
echo "PASSED: the sender knows that the file arrived"
