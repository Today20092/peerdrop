#!/usr/bin/env bash
# Builds a program on the library the way another developer does: in an empty
# folder outside this workspace, with the lines in crates/peerdrop/README.md.
# Then that program and the PeerDrop CLI send each other a file. The CLI comes
# from an archive of scripts/package.py, or else from `cargo install`.
# Usage: scripts/peerdrop-clean-room.sh [repository-url [commit [archive]]]
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && (pwd -W 2>/dev/null || pwd))"
repo="${1:-file:///${here#/}}"
rev="${2:-$(git -C "$here" rev-parse HEAD)}"
archive="${3:+$(realpath "$3")}"
room="$(mktemp -d)"
serve=
trap '[ -z "$serve" ] || { kill "$serve"; wait "$serve"; } 2>/dev/null || true; rm -rf "$room"' EXIT
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$room/target}/clean-room"
cd "$room"

mkdir cli
if [ -n "$archive" ]; then
  echo "== unpack $archive"
  case "$archive" in
    # Git Bash has no unzip; the tar of Windows reads zip files.
    *.zip) "$(cygpath "$SYSTEMROOT")/System32/tar.exe" -xf "$archive" -C cli ;;
    *) tar -xzf "$archive" -C cli ;;
  esac
  peerdrop="$(echo "$room"/cli/*/peerdrop)"
else
  echo "== install the CLI from $repo at $rev"
  cargo install --quiet --locked --debug --git "$repo" --rev "$rev" peerdrop-cli --root "$room/cli"
  peerdrop="$room/cli/bin/peerdrop"
fi
"$peerdrop" --version

echo "== build a separate program on the library"
mkdir -p program/src
{
  printf '[package]\nname = "peerdrop-clean-room"\nversion = "0.0.0"\nedition = "2024"\n\n'
  # Cargo would join it to a workspace in a folder above, if there is one.
  printf '[workspace]\n\n'
  sed -n '/^```toml$/,/^```$/{/^```/!p;}' "$here/crates/peerdrop/README.md" |
    sed "s|https://github.com/Today20092/peerdrop|$repo|; s|COMMIT|$rev|"
} > program/Cargo.toml
grep -q '^peerdrop = ' program/Cargo.toml
cp "$here/crates/peerdrop/examples/swap.rs" program/src/main.rs
cargo build --quiet --manifest-path program/Cargo.toml --message-format short
# A consumer should get the bundled fixes without a patch.
if grep -q '^name = "swarm-discovery"' program/Cargo.lock; then
  echo "Unexpected external discovery dependency" >&2
  exit 1
fi
swap="$CARGO_TARGET_DIR/debug/peerdrop-clean-room"

echo "== send both ways"
export PEERDROP_HOME="$room/home"
head -c 5000000 /dev/urandom > to-cli.bin
head -c 5000000 /dev/urandom > from-cli.bin
"$peerdrop" serve --local > serve.log &
serve=$!
for _ in $(seq 100); do grep -q '"ready"' serve.log && break; sleep 0.1; done
"$peerdrop" token create --into inbox --link-file in.secret > /dev/null
"$peerdrop" token create --share from-cli.bin --link-file out.secret > /dev/null
"$swap" send in.secret to-cli.bin
"$swap" fetch out.secret got
cmp to-cli.bin inbox/to-cli.bin
cmp from-cli.bin got/from-cli.bin
for _ in $(seq 50); do grep -q '"shared"' serve.log && break; sleep 0.1; done
[ "$(grep -c '"state":"arrived"' serve.log)" = 2 ]
echo "== both files arrived byte for byte, and both programs confirmed it"
