# Verification Map

Map every kind of PeerDrop change to the exact local proof command, what CI verifies, and the minimum bar for a finishable `repro-only` draft PR.

## Application independence

Run `uv run --frozen --project interop/python pytest -q interop/python/tests/test_independence.py` for [ADR 0001](../adr/0001-public-transfer-api.md). The Python suite checks workspace dependencies. The full check builds the standalone tools and exercises Rust and Python peers. For new adapters, record real foreign-peer outcomes separately.

## Default check commands

```sh
# Fast check on changed areas while iterating
uv run --frozen --project interop/python scripts/check.py --changed

# Full local check: Rust + Python format, lint, types, unit/integration tests,
# bench smoke tests, live v2 Rust<->Python exchange, and wasm/browser tests
uv run --frozen --project interop/python scripts/check.py
```

Useful flags in [scripts/check.py](../../scripts/check.py):

- `--only PART` — run one part (`lint`, `rust`, `benches`, `python`, `live`, or `browser`); Linux CI splits these across parallel jobs, while plain `scripts/check.py` runs all of them
- `--real-timeouts` — use the full 60 s silence deadline instead of 8 s (matches CI)
- `--no-live` — skip `live_v2.py` when no LAN address is available
- `--no-site` — skip `pnpm --dir site check` (used by `check-cross-os` because the `site` job runs it separately)
- `--force` — rerun even if the current clean Git tree already passed

## Hold model tests

The §11.11 holder and sender model tests use fixed seeds for normal runs and
random seeds for the weekly job. Their shared rules are in
[hold-model-rules.md](hold-model-rules.md).

```sh
# Short fixed runs (part of normal checks; Python about 10 s)
cargo test --locked -p peerdrop --features unstable-hold --lib v2::hold::room::upload::model
uv run --frozen --project interop/python pytest interop/python/tests/test_v2_hold_model.py -q

# Three processes of the example program. On loopback, as it is a debug build.
cargo build --locked -p peerdrop --features unstable-hold --example hold
cargo test --locked -p peerdrop --features unstable-hold --test hold_example

# Long random runs (weekly job hold-model in weekly.yml). Set
# HOLD_MODEL_SECONDS=540 to repeat rounds with the next seeds for 9 minutes;
# leave it unset for one round.
HOLD_MODEL_SEED=123456 cargo test --locked -p peerdrop --features unstable-hold --lib v2::hold::room::upload::model::holder_state_machine_long -- --ignored --exact --nocapture
HOLD_MODEL_SEED=123456 uv run --frozen --project interop/python pytest interop/python/tests/test_v2_hold_model.py::test_hold_model_long -q -s
```

The weekly job sets a random `HOLD_MODEL_SEED` and `HOLD_MODEL_SECONDS=540`,
prints both replay commands, and runs both long tests side by side. Each long
test ends by itself; the job's outer `timeout` (840 s) is a failure, not a pass,
and the job also fails unless each log has `1 passed`. A failing round prints its
seed and the failing action steps/trace; copy that seed and command to repeat
the same failure in one command. The short fixed runs do not run the long tests.

To add a rule:

1. Write it once in [hold-model-rules.md](hold-model-rules.md), with the same
   assertion name in Rust and Python.
2. Add the check to `crates/peerdrop/src/v2/hold/room/upload/model.rs` and
   `interop/python/tests/test_v2_hold_model.py`.
3. Plant one fault in each peer, run the short model test, confirm the rule name
   appears in the failure and note the failing steps, then revert the plant.
4. Add a plain regression test (or a short fixed sequence in the model) when the
   random short run does not always reach the fault.

## Delivery model tests

The resuming-delivery model tests use fixed seeds for normal runs and random
seeds for the weekly job. Their shared rules are in
[delivery-model-rules.md](delivery-model-rules.md).

```sh
# Short fixed runs (part of normal checks; Rust about 14 s, Python about 7 s)
cargo test --locked -p peerdrop-cli --test v2_delivery_model delivery_model
uv run --frozen --project interop/python pytest interop/python/tests/test_v2_delivery_model.py -q

# Long random runs (weekly job model in weekly.yml). Set
# DELIVERY_MODEL_SECONDS=540 to repeat rounds with the next seeds for 9
# minutes; leave it unset for one round.
DELIVERY_MODEL_SEED=123456 DELIVERY_MODEL_SECONDS=540 cargo test --locked -p peerdrop-cli --test v2_delivery_model delivery_model_long -- --ignored --exact --nocapture
DELIVERY_MODEL_SEED=123456 DELIVERY_MODEL_SECONDS=540 uv run --frozen --project interop/python pytest interop/python/tests/test_v2_delivery_model.py::test_delivery_model_long -q -s
```

The weekly job sets a random `DELIVERY_MODEL_SEED` and
`DELIVERY_MODEL_SECONDS=540`, prints both replay commands, and runs both long
tests side by side. Each long test ends by itself; the job's outer `timeout`
(840 s) is a failure, not a pass, and the job also fails unless each log has
`1 passed`. A failing round prints its seed and the failing action steps/trace;
copy that seed and command to repeat the same failure in one command. In
Rust, a race can change the later steps; the printed trace is what ran. The short
fixed runs do not run the long tests.

A scheduled run of `check`, `package`, `soak` or `weekly` that does not succeed
opens the issue "Scheduled run of ... failed", or adds a comment to it, with the
seed, the steps and the command (`nightly-issue.yml`). Close it when the cause is fixed, not when a later run
passes: that one searched with other seeds.

Start the long random runs by hand with `gh workflow run weekly.yml --ref BRANCH`.
It starts the other weekly tests too.

To add a rule:

1. Write it once in [delivery-model-rules.md](delivery-model-rules.md), with the
   same assertion name in Rust and Python.
2. Add the check to `crates/peerdrop-cli/tests/v2_delivery_model.rs` and
   `interop/python/tests/test_v2_delivery_model.py`.
3. Plant one fault in each peer, run the short model test, confirm the rule name
   appears in the failure and note the failing steps, then revert the plant.
4. Add a plain regression test (or a short fixed sequence in the model) when
   the random short run does not always reach the fault.

## Permission model tests

The model tests of tokens work like the delivery model tests above, with
`PERMISSION_MODEL_SEED` and `PERMISSION_MODEL_SECONDS`, and the weekly job
`model`. Their rules are in
[permission-model-rules.md](permission-model-rules.md). Add a rule in the same
four steps.

```sh
# Short fixed runs (part of normal checks; about 10 s each)
cargo test --locked -p peerdrop --test v2_permission_model
uv run --frozen --project interop/python pytest interop/python/tests/test_v2_permission_model.py -q

# Long random runs
PERMISSION_MODEL_SEED=123456 PERMISSION_MODEL_SECONDS=540 cargo test --locked -p peerdrop --test v2_permission_model permission_model_long -- --ignored --exact --nocapture
PERMISSION_MODEL_SEED=123456 PERMISSION_MODEL_SECONDS=540 uv run --frozen --project interop/python pytest interop/python/tests/test_v2_permission_model.py::test_permission_model_long -q -s
```

## Pairing model tests

These work the same way, with `PAIRING_MODEL_SEED`, `PAIRING_MODEL_SECONDS` and
the weekly job `model`. Their rules are in
[pairing-model-rules.md](pairing-model-rules.md). The Rust model is a module of
`v2_pair.rs`, because it uses the devices of those tests. Three devices spread a
random search thin, so both models also play a few fixed lists of steps
(`fixed_steps`): add one there when a planted fault is not always found.

```sh
# Short fixed runs (part of normal checks; Rust about 10 s, Python about 20 s)
PEERDROP_TEST_LOOPBACK=1 cargo test --locked -p peerdrop --test v2_pair model::
uv run --frozen --project interop/python pytest interop/python/tests/test_v2_pairing_model.py -q

# Long random runs
PAIRING_MODEL_SEED=123456 PAIRING_MODEL_SECONDS=540 PEERDROP_TEST_LOOPBACK=1 cargo test --locked -p peerdrop --test v2_pair model::pairing_model_long -- --ignored --exact --nocapture
PAIRING_MODEL_SEED=123456 PAIRING_MODEL_SECONDS=540 uv run --frozen --project interop/python pytest interop/python/tests/test_v2_pairing_model.py::test_pairing_model_long -q -s
```

## Receive grant model tests

These work the same way, with `GRANT_MODEL_SEED`, `GRANT_MODEL_SECONDS` and the
weekly job `model`. Their rules are in
[receive-grants.md](../protocol/extensions/receive-grants.md#what-the-random-tests-check).
Each was written without reading the other. Lost settings are not in the Python
model: the shared cases cover them.

```sh
# Short fixed runs (part of normal checks; Python about 20 s)
PEERDROP_TEST_LOOPBACK=1 cargo test --locked -p peerdrop --features unstable-receive-grants --test v2_grant_model
uv run --frozen --project interop/python pytest interop/python/tests/test_v2_grant_model.py -q

# Long random runs
GRANT_MODEL_SEED=123456 GRANT_MODEL_SECONDS=540 PEERDROP_TEST_LOOPBACK=1 cargo test --locked -p peerdrop --features unstable-receive-grants --test v2_grant_model grant_model_long -- --ignored --exact --nocapture
GRANT_MODEL_SEED=123456 GRANT_MODEL_SECONDS=540 uv run --frozen --project interop/python pytest interop/python/tests/test_v2_grant_model.py::test_grant_model_long -q -s
```

## Change kind -> proof -> CI -> minimum `repro-only` PR bar

| Change kind | Exact local proof command(s) | CI coverage | Minimum `repro-only` PR bar |
| --- | --- | --- | --- |
| **Rust library** (`crates/peerdrop/`) | `cargo nextest run --locked -p peerdrop TEST_NAME`<br>`SCENARIO=NAME cargo test --locked -p peerdrop --test scenarios`<br>`cargo clippy --locked --workspace --all-targets -- -D warnings`<br>`cargo fmt --check`<br>`cargo test --locked -p peerdrop --bench recovery --bench paging --bench ttfb --bench windows --bench soak --bench many --bench compress --bench pair`<br>`cargo semver-checks --package peerdrop --package peerdrop-sendme` (public API, [versioning.md](../versioning.md#the-rust-library))<br>`cargo package --locked -p peerdrop -p peerdrop-localsend -p peerdrop-sendme -p peerdrop-cli` | [.github/workflows/check.yml](../../.github/workflows/check.yml) (`lint` on all PRs; `check-rust` and `check-api` on ready PRs/`full-ci`; `check-cross-os` on `main`, nightly, or `full-ci` PRs via [.github/workflows/full-ci.yml](../../.github/workflows/full-ci.yml)); [.github/workflows/package.yml](../../.github/workflows/package.yml) (nightly, and on PRs that change packaging or a manifest) | Minimal failing test in `crates/peerdrop/tests/` (e.g. `v2_fixtures.rs`, `v2_recovery.rs`, `routes.rs`, `scenarios.rs`) with exact `cargo nextest run` command and red output |
| **CLI** (`crates/peerdrop-cli/`) | `cargo nextest run --locked -p peerdrop-cli TEST_NAME`<br>`cargo run --locked -p peerdrop-cli -- describe`<br>`cargo build --locked -p peerdrop-cli && uv run --frozen --project interop/python python interop/python/live_v2.py --peer target/debug/peerdrop`<br>If v1 touched: `uv run --frozen --project interop/python python interop/python/live.py --peer "$(pwd)/target/debug/peerdrop"`<br>Archive check: `uv run --no-project python scripts/package.py --twice` | `check.yml` (`lint`, `check-rust`, `check-python`, `check-live`, `check-api`; `check-cross-os` on `main`/nightly/`full-ci`; `compatibility` on ready protocol PRs/`full-ci`); `package.yml` (nightly, and on PRs that change packaging or a manifest: `scripts/package.py --twice` + `scripts/peerdrop-clean-room.sh`) | Failing test in `crates/peerdrop-cli/tests/cli.rs` (plus sanitized `peerdrop doctor` and `--trace-out trace.jsonl` if reproducing a runtime issue) |
| **Browser / WebAssembly** (`crates/peerdrop-web/`, `interop/web/`) | `CC_wasm32_unknown_unknown=clang AR_wasm32_unknown_unknown=llvm-ar cargo clippy --locked -p peerdrop -p peerdrop-web --target wasm32-unknown-unknown -- -D warnings`<br>`CC_wasm32_unknown_unknown=clang AR_wasm32_unknown_unknown=llvm-ar cargo build --locked -p peerdrop-web --release --target wasm32-unknown-unknown`<br>`cargo build --locked -p peerdrop-web --example web && target/debug/examples/web bundle target/wasm32-unknown-unknown/release/peerdrop_web.wasm target/web`<br>`PEERDROP_WEB="$(pwd)/target/web" PEERDROP_WEB_TOOL="$(pwd)/target/debug/examples/web" uv run --frozen --project interop/python pytest interop/python/browser -q -n 2` | `check.yml` (`check-browser` runs Playwright Chromium tests on ready PRs/`full-ci`; `compatibility-head`/`compatibility-base`/`compatibility` run `compatibility.py --out ... --browser`) | Failing test in `interop/python/browser/` or failing `kit.py --role browser-peer --relay URL --only TEST_ID -- python interop/python/adapters/browser_peer.py target/web` |
| **Python peer** (`interop/python/`) | `uv run --frozen --project interop/python ruff format --check .`<br>`uv run --frozen --project interop/python ruff check .`<br>`uv run --frozen --project interop/python ty check`<br>`uv run --frozen --project interop/python pytest interop/python/tests -q -n 8`<br>`uv run --frozen --project interop/python python interop/python/kit.py --role full-peer -- python interop/python/adapters/python_peer.py` | `check.yml` (`lint`, `check-python`, and `compatibility` Python peer adapter) | Failing `pytest` test in `interop/python/tests/` or failing `kit.py --role full-peer --only TEST_ID` check |
| **Packages for other languages** (`scripts/sdk_package.py`, `interop/node/`, [packages.md](../bindings/packages.md)) | `pnpm --dir site install --frozen-lockfile`<br>`uv run --frozen --project interop/python pytest -q -rs interop/python/tests/test_sdk_package.py`<br>`cargo build --locked -p peerdrop-cli && uv run --frozen --project interop/python python scripts/sdk_package.py --pair --node target/debug/peerdrop` (needs Node.js, Bun and pnpm; its Rust program listens on all addresses) | `check.yml` (`check-python` packs and installs, on ready PRs/`full-ci`; `site` does too when its files change, also on drafts); `package.yml` (the `sdk` job exchanges files on four systems, nightly and on demand, not on PRs) | Failing test in `interop/python/tests/test_sdk_package.py` |
| **Wire rule, schema, fixtures, conformance** (`docs/protocol/`) | Regenerate fixtures (never hand-edit JSON):<br>`uv run docs/protocol/fixtures/generate_v2.py`<br>`uv run docs/protocol/fixtures/scenarios_v2.py`<br>If `rules-v2.json` changed: `uv run --frozen --project interop/python python interop/python/kit.py --write-docs`<br>Verify both peers + compare vs base:<br>`cargo nextest run --locked -p peerdrop --test v2_fixtures --test scenarios`<br>`uv run --frozen --project interop/python pytest interop/python/tests`<br>`uv run --frozen --project interop/python python interop/python/compatibility.py --out ../reports-change --browser`<br>`uv run --frozen --project interop/python python interop/python/compare.py docs/protocol/compatibility ../reports-change --evidence ../evidence.json --summary ../summary.md` | `check.yml` (`lint`, `check-rust`, `check-python`, `check-live`, `check-browser`, `check-api`, plus `compatibility-head`/`compatibility-base`/`compatibility` which build base and head reports in parallel with Chromium, reuse cached base reports per base commit, and fail via `compare.py` on any regression) | New failing vector in `generate_v2.py` or scenario in `scenarios_v2.py` (regenerated JSON) + `rules-v2.json` link if applicable, with `kit.py --only TEST_ID` failing on the affected peer and `contract_blake3` recorded |
| **Website & published docs** (`site/`, `docs/`, `skills/`, `brand/`, `SECURITY.md`) | `pnpm --dir site check` (runs `typecheck`, `format:check`, `lint`, `check:colors`, and `build` with `sync-brand` + `pagefind`) | [.github/workflows/check.yml](../../.github/workflows/check.yml) (`site` job under `ci-ok`, runs on drafts too) and [.github/workflows/site.yml](../../.github/workflows/site.yml) (deploy on `main`) | Reproducible `pnpm --dir site check` failure or broken link/render test |
| **Performance** (`scripts/perf.py`, `crates/peerdrop/benches/`) | `python scripts/perf.py --base REV --out /tmp/perf-out` (default base: merge-base with `main`; exits `1` on confirmed `slower`)<br>`uv run --frozen --project interop/python pytest interop/python/tests/test_perf.py`<br>`cargo test --locked -p peerdrop --bench ttfb` | [.github/workflows/speed.yml](../../.github/workflows/speed.yml) runs `python3 scripts/perf.py --base "$BASE"` on ready PRs and `full-ci` drafts (skipping `site/**` and `brand/**`); [.github/workflows/soak.yml](../../.github/workflows/soak.yml) and [.github/workflows/routes.yml](../../.github/workflows/routes.yml) (ready PRs/`full-ci`, cancelling superseded runs) cover extended soak/netem runs | `python scripts/perf.py --out ...` output (`report.md` + `report.json`) showing a confirmed `slower` verdict, or a minimal benchmark in `crates/peerdrop/benches/` showing the slowdown |

## Notes and prerequisites

- **No listening outside loopback:** on a computer where a new listening program makes the system ask its user (Windows Firewall), set `PEERDROP_TEST_LOOPBACK=1`. In a debug build it holds each socket of the library, `serve`, `send` and `fetch` to loopback, also with `--experimental-lan-tcp`, and turns mDNS off. `localsend`, `wormhole`, `sendme` and `relay` refuse to run with it. A release build ignores it. Some tests open their own sockets on all addresses. Leave these to CI there:
  - In `crates/peerdrop/tests/`, the files `nearby`, `private`, `routes`, `v2_hold_give` and `v2_pair`, plus `rust_and_python_exchange_small_batches_both_ways` in `v2_small_batch` (its Python peer listens on all IPv4 addresses).
  - The tests of `peerdrop-wormhole`, the unit tests in `mdns::swarm::tests` and `requesting_a_port_keeps_ipv6_when_available`.
  - On Windows and macOS, the unit tests `an_unavailable_explicit_tcp_port_is_not_replaced`, `a_dual_stack_server_already_answers_ipv4` and `a_wildcard_server_owns_the_port_even_when_each_card_can_bind`.
- **Wasm & browser checks locally:** require `rustup target add wasm32-unknown-unknown`, LLVM (`clang` and `llvm-ar`), and `uv run --frozen playwright install chromium` (run inside `interop/python`). Without them, `scripts/check.py` skips the web page locally and prints `NOT CHECKED`; CI (`CI=true`) never skips them.
- **Full browser matrix for release candidates:** `uv run --frozen --project interop/python python interop/python/compatibility.py --out ../candidate-reports --browser-full` (see [docs/protocol/compatibility/README.md](../protocol/compatibility/README.md)).
- **`bao-v2.json` exception:** regenerated by the Rust test `crates/peerdrop/tests/v2_bao.rs`, not `generate_v2.py`.
- **`interop/clean-room`:** excluded from `ruff.toml` and `ty.toml`; leave untouched as build-trial evidence.
- **Refreshing committed compatibility reports:** a rule pull request only runs `uv run --frozen --project interop/python python interop/python/compatibility.py --write-docs`. The reports themselves come from CI, in their own pull request: see [Make the reports again](../protocol/compatibility/README.md#make-the-reports-again).
- **Commands in the first guide (`docs/protocol/minimal-v2.md`):** `PEERDROP_CLI=PATH uv run --frozen --project interop/python pytest -q -rs interop/python/tests/test_command_guide.py` runs its blocks from the page. `check-live` does it on each pull request. The Rust program builds the released crate, so set `GITHUB_EVENT_NAME=schedule` to run it by hand; CI does each night. `test_kit.py` runs its kit commands.
- **Single-check kit loop:** `kit.py` prints `next_command` on every failure so you can rerun that exact `test_id` while iterating; see [docs/protocol/conformance.md](../protocol/conformance.md#check-a-version-2-peer).
- **External `repro-only` PR checklist:** must include (1) deterministic red test, kit case, or `perf.py` report, (2) exact failing command, (3) base commit SHA, (4) Draft PR state + `repro-only` checked in the PR template (a maintainer adds the `repro-only` label for external contributors), and (5) privacy attestation (no secrets, tokens, or private paths).
