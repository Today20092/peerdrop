#!/usr/bin/env bash
# One local HTTPS relay, an HTTPS page and the CLI, without access to any other network.
set -euo pipefail
umask 077
if [[ $# == 2 ]]; then
    test "$(id -u)" != 0
    export PLAYWRIGHT_BROWSERS_PATH="${PLAYWRIGHT_BROWSERS_PATH:-${XDG_CACHE_HOME:-$HOME/.cache}/ms-playwright}"
    exec timeout -k 5 420 unshare --user --map-root-user --net --mount --propagation private --pid --fork --kill-child \
        bash "$(realpath "$0")" "$(realpath "$1")" "$(realpath "$2")" "$(readlink /proc/self/ns/net)" "$(readlink /proc/self/ns/mnt)"
fi
test "$#" = 4
test "$$" = 1
test "$(id -u)" = 0
test "$(awk 'NR==1{print $1,$3}' /proc/self/uid_map)" = '0 1'
test "$(readlink /proc/self/ns/net)" != "$3"
test "$(readlink /proc/self/ns/mnt)" != "$4"
test -z "$(ip route show default)"
test -x "$1"
test -s "$2/peerdrop_web_bg.wasm"
study=$(dirname "$(realpath "$0")")
mount -t tmpfs -o nosuid,nodev,size=768m tmpfs /run
mount -t tmpfs -o nosuid,nodev,size=512m tmpfs /tmp
ip link set lo up
ip address add 198.18.0.1/32 dev lo
printf '%s\n' '127.0.0.1 localhost' '198.18.0.1 relay.loop.test relay.loop.test.' > /run/hosts
mount --bind /run/hosts /etc/hosts
: > /run/empty
mount --bind /run/empty /etc/resolv.conf
unset DISPLAY WAYLAND_DISPLAY XDG_DATA_HOME XDG_CONFIG_HOME XDG_CACHE_HOME XDG_RUNTIME_DIR NSS_DEFAULT_DB_TYPE
unset ALL_PROXY HTTP_PROXY HTTPS_PROXY NO_PROXY all_proxy http_proxy https_proxy no_proxy
export HOME=/run/lab PEERDROP_HOME=/run/relay TMPDIR=/tmp PYTHONDONTWRITEBYTECODE=1
mkdir -m 700 "$HOME"
cd "$HOME"
# Trust this issuer only in the disposable Chromium profile. Test keys never leave tmpfs.
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -days 1 -subj /CN=PeerDropTest \
    -keyout ca.key -out ca.pem -addext 'basicConstraints=critical,CA:TRUE' 2>/dev/null
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -keyout server.key \
    -out server.csr -subj /CN=relay.loop.test 2>/dev/null
printf '%s\n' 'basicConstraints=critical,CA:FALSE' 'subjectAltName=DNS:relay.loop.test,IP:127.0.0.1' \
    'extendedKeyUsage=serverAuth' > leaf.ext
openssl x509 -req -days 1 -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial -out server.pem -extfile leaf.ext 2>/dev/null
db="$HOME/.local/share/pki/nssdb"
mkdir -p "$db"
certutil -N -d "sql:$db" --empty-password
certutil -A -d "sql:$db" -i ca.pem -n PeerDropTest -t 'C,,'
exec uv run --offline --frozen --project "$study/../python" python -I "$study/volunteer_browser.py" "$1" "$2"
