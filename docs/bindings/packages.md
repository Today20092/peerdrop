# Packages, and what each one was tested with

The Rust library and command have [release and rollback instructions](../versioning.md#move-to-version-2). The Rust adapters are on crates.io too. The other packages below are local examples. None of them is a stable language binding.

| Target | What you can use | Registry or remaining work |
| --- | --- | --- |
| Rust library | `scripts/sdk_package.py` builds a separate program on the packed crate | [`peerdrop` on crates.io](https://crates.io/crates/peerdrop) |
| `peerdrop` command | Archives for Windows, Linux and macOS from `scripts/package.py`. A separate program exchanges files with it in `scripts/peerdrop-clean-room.sh` | [`peerdrop-cli` on crates.io](https://crates.io/crates/peerdrop-cli) |
| Rust adapters for LocalSend, sendme and Magic Wormhole | [What each one does](adapter-crates.md) and what it was tested with | [`peerdrop-localsend`](https://crates.io/crates/peerdrop-localsend), [`peerdrop-sendme`](https://crates.io/crates/peerdrop-sendme) and [`peerdrop-wormhole`](https://crates.io/crates/peerdrop-wormhole) on crates.io |
| Browser (WebAssembly) | The [web page](../../interop/web/README.md) of this repository | An npm package |
| Node.js, Bun | Private `peerdrop-local` package with TypeScript types for send, fetch and check | Stable host API, support on other platforms and npm release |
| Python | A local `peerdrop-py` wheel. The independent peer exchanges files with the packed Rust crate | Stable SDK interface and PyPI release |
| Swift, Kotlin on Android, Dart | None. [What to bind](../bindings.md) | The interface, then a package for each |

## Windows and Linux package trials

On 28 December 2026 a clean consumer on Windows 11 x86-64 built the Rust crate
from [bf836a2](https://github.com/Today20092/peerdrop/tree/bf836a2532eebaf8eac7abdc783b1fcd9b8e4414).
The Python wheel, Node.js 26.15.1 and Bun 1.5.0 each passed send, refusal and
fetch. The JavaScript example used the published 0.2.0 command. The
[build record](../protocol/compatibility/trials/packages-bf836a2-windows.json)
includes the toolchain and the SHA-256 of each archive. All three matched the
files on disk. Cancellation and mobile packages were outside this run.

```sh
uv run --frozen --project interop/python python scripts/sdk_package.py --pair --node /path/to/peerdrop.exe --out ../peerdrop-packages
```

On Ubuntu 26.04.1 x86-64 the [same wheel and JavaScript archive](../protocol/compatibility/trials/packages-bf836a2-linux.json)
matched those sizes and digests. The unchanged example used the Linux 0.2.0
command with Node.js 26.13.1 and Bun 1.5.0. Each sent and fetched 65,537
bytes on loopback, checked the contents and receipt, and refused a declined
offer. Both rejected invitations for the wrong operation. The Linux run
used cached dependencies in a fresh environment and did not rebuild Rust.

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

On the third send, the Python receiver calls `Peer.cancel()` while answering
yes. This makes it accept the offer and then cancel the transfer. Stopping
before consent would count as a decline (§6.7, rule 7). The sender must print
`cancelled` and return a failure status. The receiver must report a saved
item and a cancelled item. The first file must be unchanged and alone in
the inbox. This covers cancellation by the receiver at the start of a transfer.
Sender and mid-file cancellation remain untested here.
With `--node`, the Node and Bun examples report the receiver's cancellation
with exit code 7. The JavaScript client cannot stop a running transfer.

Look for `ok: true`, `send: saved`, `refused: true`, `fetch: saved` and
`cancelled: true` in the JSON result. With `--out`, compare the two SHA-256
values in `report.json` with the archives before reusing them. This tests a
fresh install, without claiming compatibility with an earlier release. Keep the
previous archives and their dependency lock together for rollback.
The Python package has no reserved registry name. Python uses the native iroh wheel in process, so a pure Python wheel
alone cannot establish support for another OS or CPU.

## Use the command from Node.js or Bun

The [TypeScript client](../../interop/node/index.ts) accepts command versions
0.2.x and 0.3.x with version 1 of the JSON replies. It rejects 0.1.0, prereleases
and every other version.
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

In your own app, install the tarball you built, for example `pnpm add ./peerdrop-local-0.3.2.tgz`.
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
