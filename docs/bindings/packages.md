# Packages, and what each one was tested with

Nothing is on a package registry yet. [#41](https://github.com/Today20092/peerdrop/issues/41) prepares the Rust crate, and [#45](https://github.com/Today20092/peerdrop/issues/45) decides when to publish. This page says which package works today outside this repository.

| Target | Today | Remaining |
| --- | --- | --- |
| Rust library | `scripts/sdk_package.py` builds a separate program on the packed crate | Publishing |
| `peerdrop` command | Archives for Windows, Linux and macOS from `scripts/package.py`. A separate program exchanges files with it in `scripts/peerdrop-clean-room.sh` | Publishing the crate |
| Browser (WebAssembly) | The [web page](../../interop/web/README.md) of this repository | An npm package |
| Node.js, Bun | Private `peerdrop-local` package with TypeScript types for send, fetch and check | Stable host API, support on other platforms and npm release |
| Python | A local `peerdrop-py` wheel. The independent peer exchanges files with the packed Rust crate | Stable SDK interface and PyPI release |
| Swift, Kotlin on Android, Dart | None. [What to bind](../bindings.md) | The interface, then a package for each |

## Check the Rust crate

```sh
python scripts/sdk_package.py
```

It packs the crate, unpacks it in an empty folder outside the checkout, and writes a program there: [`swap.rs`](../../crates/peerdrop/examples/swap.rs) with the dependency lines of the [crate's README](../../crates/peerdrop/README.md). It fails if that program would take any other package from this disk, and then builds it. It prints the toolchain, the target, the version, the license and the SHA-256 of the crate as one line of JSON. It publishes nothing and reads no credentials.

`interop/python/tests/test_sdk_package.py` runs the same check without the build. It also adds a dependency on a sibling folder, and expects that to be found. A source file that is missing from the package shows only in the build.

A checksum changes with every commit, because the crate names the commit that it was made from.

## Install the Python wheel and exchange files

Run this from the repository root with Rust, Python 3.12 or newer and uv 0.14.
Choose a new output folder. Omit `--out` to discard both archives after the check.

```sh
python scripts/sdk_package.py --pair --out ../peerdrop-packages
```

The check builds the Rust consumer above and a wheel with the peer, its word list
and both licenses. It installs the locked runtime dependencies by hash, installs
the wheel without an index and checks the dependency versions. The
[Python example](../../interop/python/examples/packed_pair.py) runs in an isolated
interpreter outside this checkout. It binds to loopback with relays off.
It checks that both examples reject the wrong kind of link, accepts a generated file once,
declines a second send and lets the Rust program fetch the saved file. It compares
the bytes at both destinations. Only the test directory receives files.

Look for `ok: true`, `send: saved`, `refused: true` and `fetch: saved` in the
JSON result. With `--out`, compare the two SHA-256 values in `report.json`
with the archives before reusing them. This tests a fresh install, without
claiming compatibility with an earlier release. Keep the previous pair of
archives and its dependency lock together for rollback. No registry name is
reserved. Python uses the native iroh wheel in process, so a pure Python wheel
alone cannot establish support for another OS or CPU.

## Use the command from Node.js or Bun

The [TypeScript client](../../interop/node/index.ts) accepts command versions
0.2.x and 2.0.x with version 1 of the JSON replies. It rejects prereleases.
Before every send, fetch or check it runs
`peerdrop describe`, with a 10-second timeout and a 1 MiB output limit. It checks
again even when the path is unchanged, because a rollback can replace the program.
Use a trusted executable and change versions only **between** calls.

If the command reports an incompatible version, the client returns `unsupported`.
If it cannot read a valid reply from `describe`, it returns `unconfirmed`.
In both cases it stops before the operation, and an earlier transfer stays unsettled.
A transfer that started and lost its answer also returns `unconfirmed`, and your
app cannot tell the two apart. After either result, restore a compatible command
if needed and check the same ID in the same home before sending again.
See the [upgrade and rollback results](../protocol/compatibility/local-programs.md#nodejs-and-bun-after-a-rollback).

The client needs no native addon or JavaScript dependencies. Run this check
with the tools above plus pnpm, Node.js and Bun. Run the live package exchanges
separately from CI and `scripts/check.py`. Use the executable from this checkout.
Replace the final path if you set `CARGO_TARGET_DIR`. On Windows it ends in `.exe`.
When testing two revisions on one machine, keep the [builds separate](../protocol/compatibility/pairs.md).

```sh
pnpm --dir site install --frozen-lockfile
cargo build --locked -p peerdrop-cli
python scripts/sdk_package.py --node target/debug/peerdrop --out ../peerdrop-with-js
```

The check uses the site's TypeScript compiler. It packs the compiled module, types
and licenses, installs the tarball offline into a new project, compares the installed
files and runs the [example](../../interop/node/swap.mjs) with both runtimes. Each
saved result needs a separate check of the same ID. Tests used Node 26.15.1
on Windows x64, Node 26.13.1 on Linux x64 and Bun 1.5.0 on both systems.
These versions record the trials. They do not set minimums.

In your own app, install the tarball you built, for example `pnpm add ./peerdrop-local-0.2.0.tgz`.
Supply absolute paths to a trusted executable, a private home, your file and an
invitation file. Keep the delivery ID and home across restarts.

```ts
import { transfer } from "peerdrop-local"

const job = { executable, home, id: "report-1" }
const outcome = await transfer({ ...job, op: "send", source, link })
if (outcome === "unsupported") {
  // Stop and restore a compatible command before checking this delivery.
} else if (outcome === "unconfirmed") {
  const status = await transfer({ ...job, op: "check" })
  // Stop here and show the status to the person who started the transfer.
}
```

Use `op: "fetch"` with `into` and `link` to receive a share. The example passes
`--local`, so use only a trusted link. A direct address may be outside the LAN.
It tries once. An `arrived` check confirms the delivery without distinguishing
storage types. Only a `saved` receipt confirms a durable save. Keep a
`received` handoff distinct. Stop on refusal, cancellation or uncertainty.
For a listening inbox with an approval prompt, use the [private child process](stdio.md).
