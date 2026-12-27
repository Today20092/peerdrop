#!/bin/sh
# Run one Linux-only study with a fresh home, loopback and no host network or credentials.
set -eu
umask 077
study=$(cd "$(dirname "$0")" && pwd)
py=python3
name=${1:-}
case "$name" in
    direct|cross_quic) set -- ;;
    channel)
        case "$2" in chromium|firefox|webkit) ;; *) exit 2 ;; esac
        browser=$(realpath "$3")
        set -- --ro-bind "$(dirname "$browser")" /browser --setenv ENGINE "$2" \
            --setenv ENGINE_BIN "/browser/$(basename "$browser")" --ro-bind "$(realpath "$4")" /bundle.js \
            --ro-bind /etc/fonts /etc/fonts --ro-bind /etc/os-release /etc/os-release
        if [ -n "${STUDY_LIBS:-}" ]; then
            set -- "$@" --ro-bind "$STUDY_LIBS" /browser/minibrowser-wpe/sys/lib
        fi ;;
    localsend|sendme) set -- --ro-bind "$(realpath "${2:?provide the executable path}")" /app ;;
    handoff) set -- --ro-bind "$(realpath "${2:?provide the PeerDrop executable path}")" /peerdrop ;;
    bridge|installed)
        case "$2" in localsend|sendme) ;; *) exit 2 ;; esac
        set -- --setenv BRIDGE "$2" --ro-bind "$(realpath "$3")" /app --ro-bind "$(realpath "$4")" /peerdrop
        if [ "$name" = installed ]; then
            set -- "$@" --ro-bind "$study/../local" /interop/local --ro-bind "$study/../../docs/bindings" /docs/bindings
        fi ;;
    upgrade)
        set -- --ro-bind "$(realpath "$2")" /peerdrop --ro-bind "$(realpath "$3")" /other --setenv OTHER_SHA256 "$4" \
            --ro-bind "$study/../local" /interop/local --ro-bind "$study/../../docs/bindings" /docs/bindings \
            --ro-bind "$study/../../docs/protocol" /docs/protocol
        for file in kit.py live.py live_v2.py pair_matrix.py peerdrop_kit; do
            set -- "$@" --ro-bind "$study/../python/$file" "/interop/python/$file"
        done ;;
    *) echo 'Expected localsend, sendme, bridge, installed, upgrade, direct, cross_quic, channel or handoff' >&2; exit 2 ;;
esac
case "$name" in
    sendme|direct|cross_quic|channel|handoff|bridge|installed|upgrade)
        venv="${STUDY_VENV:-$study/../python/.venv}/bin/python"
        base=$("$venv" -I -c 'import sys; print(sys.base_prefix)')
        packages=$("$venv" -I -c 'import site; print(site.getsitepackages()[0])')
        py=/runtime/bin/python3
        set -- "$@" --ro-bind "$base" /runtime --ro-bind "$packages" /packages \
            --ro-bind "$study/../python/peerdrop_py" /peerdrop_py --setenv PYTHONPATH /packages:/ ;;
esac
exec timeout -k 2 90 bwrap --die-with-parent --unshare-net --unshare-pid --unshare-ipc --unshare-uts --hostname localhost \
    --file 0 /etc/hosts --clearenv --cap-drop ALL --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib \
    --symlink usr/lib64 /lib64 --ro-bind /etc/ssl/openssl.cnf /etc/ssl/openssl.cnf --ro-bind "$study" /study \
    --ro-bind "$study/../../docs/protocol/compatibility/bridges/targets.json" /targets.json \
    "$@" --dev /dev --proc /proc --tmpfs /tmp --dir /tmp/lab \
    --setenv LC_ALL C.UTF-8 --setenv PATH /usr/bin:/bin --setenv HOME /tmp/lab \
    --setenv TOKIO_WORKER_THREADS 1 --setenv RAYON_NUM_THREADS 1 --chdir /tmp/lab \
    "$py" -B "/study/$name.py" <<EOF
127.0.0.1 localhost
::1 localhost
EOF
