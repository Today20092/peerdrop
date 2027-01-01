#!/usr/bin/env bash
# Run from this directory. Only the test driver uses Node.
set -euo pipefail
root=$PWD
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
cargo build --locked -p peerdrop-altersend --example altersend_trial
target=$(cargo metadata --locked --no-deps --format-version 1 | node -p "JSON.parse(require('fs').readFileSync(0)).target_directory")
export TRIAL_BIN="$target/debug/examples/altersend_trial" RESULTS="$tmp/results"
git clone -q --depth 1 --filter=blob:none --sparse -b v2.2.0 https://github.com/denislupookov/altersend "$tmp/source"
cd "$tmp/source"
test "$(git rev-parse HEAD)" = 5b8acd38246445f2be03c8af815754d0f6de0eea
git sparse-checkout set packages/core packages/drive
npm ci --ignore-scripts --no-fund --no-audit -w packages/core -w packages/drive
npm run build -w packages/drive
cp "$root/trial.test.mjs" packages/core/
touch "$RESULTS"
run=(npm test -w packages/core -- trial.test.mjs --silent)
if [[ -n ${GITHUB_ACTIONS:-} ]]; then
  # Only loopback exists during the trial. Drop privileges before running the peers.
  run=(sudo unshare -n bash -c 'ip link set lo up && exec "$@"' _
    runuser -u "$USER" -- env PATH="$PATH" TRIAL_BIN="$TRIAL_BIN" RESULTS="$RESULTS" "${run[@]}")
fi
status=0
"${run[@]}" || status=$?
cat "$RESULTS"
exit "$status"
