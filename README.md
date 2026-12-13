# PeerDrop

Send files and folders between independent apps over iroh. Both peers authenticate their connection. Encrypted data can travel directly or through a relay. No Waft installation or account is required.

**Start here** · [Send a file](docs/commands.md) · [Rust SDK](crates/peerdrop) · [Command](crates/peerdrop-cli) · [Python example](interop/python) · [Connect to Waft](docs/protocol/README.md)

## Implement PeerDrop

The [v1 wire specification](docs/protocol/peerdrop-v1.md) and [conformance cases](docs/protocol/conformance.md) describe the released protocol. Implement one role first. Check its exact messages against the [JSON fixtures](docs/protocol/fixtures), then exchange files with a separate program.

The [v2 working specification](docs/draft.md) and [v2 wire architecture contract](docs/protocol/v2-architecture.md) describe the planned comprehensive protocol. See the [research](docs/research.md) and [work map](docs/roadmap.md). Proposed v2 capabilities do not imply support in v1.

## Check a change

Run `cargo test --locked --workspace` from this folder. From `interop/python`, run `uv run --frozen pytest`. For cross-language tests, build the command with `cargo build --locked -p peerdrop-cli` and pass its absolute path to `uv run --frozen python live.py --peer PATH` from the Python folder. Allow about 1 GB of temporary space.

For a wire change include the rule, language-neutral fixtures and observable results in both implementations. Preserve v1 compatibility or use a separate experimental binding. Report a problem with a redacted message sequence. Never include access links or private keys.

## Origin and licensing

Extracted from [Waft at 4cb9b155](https://github.com/Today20092/waft/tree/4cb9b15513525bab3b6cd855eebee9981432426d) under [ADR 0019](https://github.com/Today20092/waft/blob/main/docs/adr/0019-open-transfer-protocol.md). Existing Waft releases remain available there. This project has its own release cycle.

Code is available under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). The v1 specification and conformance fixtures also offer CC0-1.0. The [patched swarm-discovery dependency](vendor/swarm-discovery/WAFT.md) retains its Apache 2.0 licence.
