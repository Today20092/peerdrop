# Exchange files with AlterSend 2.2.0

From this directory on Linux with stable Rust, Node 26, npm, Git and Bash,
run `bash run.sh`. It builds the [crate example](../../crates/peerdrop-altersend/examples/altersend_trial.rs)
and runs the unmodified [transfer worklet](https://github.com/denislupookov/altersend/tree/5b8acd38246445f2be03c8af815754d0f6de0eea/packages/core/src/worklet/transfer)
under Node with its Vitest aliases. The worklet and drive come from the
Apache-2.0 source at tag v2.2.0, pinned to commit
`5b8acd38246445f2be03c8af815754d0f6de0eea`. The script removes its checkout
on exit. Node is only for the test.

The test initializes the worklet's device identity, creates a private
five-node HyperDHT, disables file relays, checks
that seeding is unavailable and sends fresh codes to Rust on stdin. CI runs
both peers with only loopback available. Locally, use a disposable guest if
you need network isolation. The bootstrap setting alone is no sandbox.

Each direction compares SHA-256 outside the protocol for four generated
files, checks direct connections and requires receipts. When Rust hosts,
the worklet makes two concurrent `downloadFiles` calls. The other cases
check a different code, a Rust cancellation and a disconnection by the worklet.
See [results and limitations](../../docs/protocol/compatibility/bridges.md#the-altersend-crate),
including the earlier two-home trial. This does not exercise a released app.
