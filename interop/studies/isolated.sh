#!/bin/sh
# Run one Linux-only study with a fresh home, loopback and no host network or credentials.
set -eu
umask 077
study=$(cd "$(dirname "$0")" && pwd)
py=python3
name=${1:-}
case "$name" in
    direct) set -- ;;
    localsend|sendme|handoff) set -- --ro-bind "$(realpath "${2:?provide the executable path}")" /app ;;
    *) echo 'Expected localsend, sendme, direct or handoff' >&2; exit 2 ;;
esac
case "$name" in
    sendme|direct)
        venv="$study/../python/.venv/bin/python"
        base=$("$venv" -I -c 'import sys; print(sys.base_prefix)')
        packages=$("$venv" -I -c 'import site; print(site.getsitepackages()[0])')
        py=/runtime/bin/python3
        set -- "$@" --ro-bind "$base" /runtime --ro-bind "$packages" /packages \
            --ro-bind "$study/../python/peerdrop_py" /peerdrop_py --setenv PYTHONPATH /packages:/ ;;

esac
exec timeout -k 2 90 bwrap --die-with-parent --unshare-net --unshare-pid --unshare-ipc --unshare-uts \
    --clearenv --cap-drop ALL --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib \
    --symlink usr/lib64 /lib64 --ro-bind /etc/ssl/openssl.cnf /etc/ssl/openssl.cnf --ro-bind "$study" /study \
    --ro-bind "$study/../../docs/protocol/compatibility/bridges/targets.json" /targets.json \
    "$@" --dev /dev --proc /proc --tmpfs /tmp --dir /tmp/lab \
    --setenv LC_ALL C.UTF-8 --setenv PATH /usr/bin:/bin --setenv HOME /tmp/lab \
    --setenv TOKIO_WORKER_THREADS 1 --setenv RAYON_NUM_THREADS 1 --chdir /tmp/lab \
    "$py" -B "/study/$name.py"
