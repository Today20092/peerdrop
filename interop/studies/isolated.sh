#!/bin/sh
# Run one Linux-only study with a fresh home, loopback and no host network or credentials.
set -eu
umask 077
study=$(cd "$(dirname "$0")" && pwd)
py=python3
name=${1:-}
limit=90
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
        mode=$2
        app=$(realpath "$3")
        cli=$(realpath "$4")
        if [ "$name" = installed ] && [ "$#" -ne 4 ]; then
            [ "$#" -eq 7 ] || [ "$#" -eq 8 ] || exit 2
            case "$7" in forward|reverse) ;; *) exit 2 ;; esac
            version=${8-0.2.0}
            case "$version" in 0.2.0|0.3.0|0.3.1|0.3.2) ;; *) exit 2 ;; esac
            set -- --ro-bind "$(realpath "$5")" /other --setenv OTHER_SHA256 "$6" --setenv DIRECTION "$7" \
                --setenv OTHER_VERSION "$version"
        else
            set --
        fi
        set -- "$@" --setenv BRIDGE "$mode" --ro-bind "$app" /app --ro-bind "$cli" /peerdrop
        if [ "$name" = installed ]; then
            set -- "$@" --ro-bind "$study/../local" /interop/local --ro-bind "$study/../../docs/bindings" /docs/bindings
        fi ;;
    upgrade|slow)
        if [ "$name" = slow ]; then
            case "${3:-}" in
                smoke|short-source|silent-source) ;;
                rust-to-python|python-to-rust) limit=700 ;;
                *) echo 'Expected smoke, short-source, silent-source, rust-to-python or python-to-rust' >&2; exit 2 ;;
            esac
            set -- --ro-bind "$(realpath "$2")" /peerdrop --setenv DIRECTION "$3"
        elif [ "$#" -eq 7 ]; then
            limit=240
            set -- --ro-bind "$(realpath "$2")" /oldest --setenv OLDEST_SHA256 "$3" \
                --ro-bind "$(realpath "$4")" /previous --setenv PREVIOUS_SHA256 "$5" \
                --ro-bind "$(realpath "$6")" /current --setenv CURRENT_SHA256 "$7" \
                --ro-bind "$study/../local" /interop/local --ro-bind "$study/../../docs/bindings" /docs/bindings
        else
            [ "$#" -eq 4 ] || exit 2
            set -- --ro-bind "$(realpath "$2")" /peerdrop --ro-bind "$(realpath "$3")" /other --setenv OTHER_SHA256 "$4" \
                --ro-bind "$study/../local" /interop/local --ro-bind "$study/../../docs/bindings" /docs/bindings
        fi ;;
    wormhole|wormhole_stop|wormhole_direct|wormhole_rebuild|wormhole_corrupt)
        : "${STUDY_VENV:?use a separate Wormhole test environment}"
        set -- --ro-bind "$(realpath "$2")" /rs --ro-bind "$STUDY_VENV/bin/wormhole" /wormhole \
            --ro-bind "$STUDY_VENV/bin/twist" /twist --ro-bind "$study/../local" /interop/local \
            --ro-bind "$study/../../docs/bindings" /docs/bindings ;;
    *) echo 'Expected localsend, sendme, bridge, installed, upgrade, slow, wormhole, wormhole_stop, wormhole_direct, wormhole_rebuild, wormhole_corrupt, direct, cross_quic, channel or handoff' >&2; exit 2 ;;
esac
case "$name" in
    installed|upgrade|slow)
        set -- "$@" --ro-bind "$study/../../docs/protocol" /docs/protocol
        for file in kit.py live.py live_v2.py pair_matrix.py peerdrop_kit; do
            set -- "$@" --ro-bind "$study/../python/$file" "/interop/python/$file"
        done ;;
esac
case "$name" in
    sendme|direct|cross_quic|channel|handoff|bridge|installed|upgrade|slow|wormhole|wormhole_stop|wormhole_direct|wormhole_rebuild|wormhole_corrupt)
        venv="${STUDY_VENV:-$study/../python/.venv}/bin/python"
        base=$("$venv" -I -c 'import sys; print(sys.base_prefix)')
        packages=$("$venv" -I -c 'import site; print(site.getsitepackages()[0])')
        py=/runtime/bin/python3
        set -- "$@" --ro-bind "$base" /runtime --ro-bind "$packages" /packages --setenv PYTHONPATH /packages:/
        if [ "${name#wormhole}" = "$name" ]; then
            set -- "$@" --ro-bind "$study/../python/peerdrop_py" /peerdrop_py
        fi ;;
esac
exec timeout -k 2 "$limit" bwrap --die-with-parent --unshare-net --unshare-pid --unshare-ipc --unshare-uts --hostname localhost \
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
