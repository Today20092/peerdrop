# Reproduce a pair of live transfers

Run from a clean checkout. The [runner](../../../interop/python/pair_matrix.py) drives the
Rust command from Python. It gives each direction fresh homes, sends one generated 4 KiB file
over iroh and removes both homes. The consent in this example is only for the generated test file.

```sh
cargo build --locked -p peerdrop-cli
uv run --frozen --project interop/python python interop/python/pair_matrix.py --peer target/debug/peerdrop --rust-revision "$(git rev-parse HEAD)"
```

Use the revision flag only for a binary built from that revision. Otherwise the binary digest
still identifies the actual build and its source revision stays null. Record the run date alongside
the artifact. The version 1 report names both builds, the kit, contract, [profile](../conformance/profiles.md),
platform and path once for all cells. Each direction has its own negotiated features, receipt and
independent comparison of the receiver's files. These checks exercise a push between the Python `full-peer` and Rust `agent-cli` roles.
They establish neither complete role coverage nor performance on a physical LAN.

A full pass exits 0. For a failure, run the cell's `rerun` command from the root with the same
binary at the documented path. An individual rerun exits 1 because the other direction is skipped.
For example, the following synthetic observation fails even with a successful command exit.

```json
{"direction":"rust-to-python","status":"fail","bytes_match":true,"saved_receipt":false,"negotiated":["multi_transfer"]}
```

A missing receipt leaves delivery uncertain. Check the delivery before another copy. Missing builds,
different contracts, an omitted direction, incomplete evidence, a timeout or an error cannot
establish a pair pass. Compare [role evidence](README.md) separately. Until release and device
jobs exist, browser, other bindings, earlier releases, mobile hardware and failed-network cases
remain unmeasured by this runner. It adds no scheduled or CI work.
