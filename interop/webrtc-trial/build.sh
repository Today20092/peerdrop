#!/bin/sh
# Builds the page of the trial into OUT. Needs what interop/web/README.md needs.
#   interop/webrtc-trial/build.sh OUT
set -eu
out=$1
cd "$(dirname "$0")/../.."
export CC_wasm32_unknown_unknown="${CC_wasm32_unknown_unknown:-clang}" AR_wasm32_unknown_unknown="${AR_wasm32_unknown_unknown:-llvm-ar}"
target=${CARGO_TARGET_DIR:-target}/trial
CARGO_TARGET_DIR=$target RUSTFLAGS="--cfg peerdrop_webrtc_trial" \
  cargo build --locked -p peerdrop-web --target wasm32-unknown-unknown --release
cargo run --locked -p peerdrop-web --example web -- bundle "$target/wasm32-unknown-unknown/release/peerdrop_web.wasm" "$out"
mkdir -p "$out/rtc"
cp interop/webrtc-trial/page/*.js "$out/"
cp interop/rtc/*.js "$out/rtc/"
