#!/usr/bin/env bash
# Installs the PeerDrop CLI and builds a program on the library the way another
# developer does: from the repository's address, outside this workspace. Then
# the two programs send each other a file.
# Usage: scripts/peerdrop-clean-room.sh [repository-url [commit]]
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && (pwd -W 2>/dev/null || pwd))"
repo="${1:-file:///${here#/}}"
rev="${2:-$(git -C "$here" rev-parse HEAD)}"
room="$(mktemp -d)"
serve=
trap '[ -z "$serve" ] || { kill "$serve"; wait "$serve"; } 2>/dev/null || true; rm -rf "$room"' EXIT
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$room/target}"
cd "$room"

echo "== install the CLI from $repo at $rev"
cargo install --quiet --locked --debug --git "$repo" --rev "$rev" peerdrop-cli --root "$room/cli"
peerdrop="$room/cli/bin/peerdrop"
"$peerdrop" --version

echo "== build a separate program on the library"
mkdir -p program/src
cat > program/Cargo.toml <<TOML
[package]
name = "peerdrop-clean-room"
version = "0.0.0"
edition = "2024"
[dependencies]
peerdrop = { git = "$repo", rev = "$rev" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
[workspace]
TOML
cp "$here/crates/peerdrop/examples/swap.rs" program/src/main.rs
cargo build --quiet --manifest-path program/Cargo.toml --target-dir "$CARGO_TARGET_DIR" --message-format short
swap="$(ls "$CARGO_TARGET_DIR"/debug/peerdrop-clean-room "$CARGO_TARGET_DIR"/debug/peerdrop-clean-room.exe 2>/dev/null | head -1)"

echo "== send both ways"
export PEERDROP_HOME="$room/home"
head -c 5000000 /dev/urandom > to-cli.bin
head -c 5000000 /dev/urandom > from-cli.bin
"$peerdrop" serve --local > serve.log &
serve=$!
for _ in $(seq 100); do grep -q '"ready"' serve.log && break; sleep 0.1; done
"$peerdrop" token create --into inbox --link-file in.link
"$peerdrop" token create --share from-cli.bin --link-file out.link
"$swap" send in.link to-cli.bin
"$swap" fetch out.link got
cmp to-cli.bin inbox/to-cli.bin
cmp from-cli.bin got/from-cli.bin
for _ in $(seq 50); do grep -q '"shared"' serve.log && break; sleep 0.1; done
[ "$(grep -c '"state":"arrived"' serve.log)" = 2 ]
echo "== both files arrived byte for byte, and both programs confirmed it"
