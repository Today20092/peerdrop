#!/bin/sh
# Build outside the checkout. Supply a verified PeerDrop archive executable.
set -eu
cli=$(realpath "$1")
dest=$2
receiver=$3
sender=$4
mkdir -p "$dest/runtime"
cp "$cli" "$dest/runtime/peerdrop.exe"
hash=$(sha256sum "$cli" | cut -d ' ' -f1)
go build -ldflags "-s -w -X main.receiver=$receiver -X main.sender=$sender -X main.binaryHash=$hash -X main.suite=${SUITE:-smoke}" -o "$dest/PeerDrop Receiver.exe" "$(dirname "$0")/main.go"
