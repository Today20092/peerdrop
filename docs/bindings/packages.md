# Packages, and what each one was tested with

The Rust library and command have [release and rollback instructions](../versioning.md#move-to-version-2). The released Rust adapters are on crates.io too. The other packages below are local examples. None of them is a stable language binding.

| You build in | Package | How your app uses it | Tested on | Oldest version tested | Where to get it |
| --- | --- | --- | --- | --- | --- |
| Rust | `peerdrop` | A library in your process | Windows x64, Linux x64 and arm64, macOS arm64 and Intel | Rust 1.92 | [crates.io](https://crates.io/crates/peerdrop) |
| Any language | The `peerdrop` command | A program that your app starts. It prints JSON | The same five | Linux with glibc 2.35. No oldest Windows or macOS was tested | [Releases](https://github.com/Today20092/peerdrop/releases/latest), [crates.io](https://crates.io/crates/peerdrop-cli) |
| TypeScript on Node.js or Bun | `peerdrop-local` | It starts the command for you. It sends, fetches and checks, and has no inbox | Windows x64, Linux x64 and arm64, macOS arm64 | Node.js 22, Bun 1.5.0, command 0.2.0 | Build it here. No npm release |
| Python | `peerdrop-py` | A library in your process, on the native iroh library | Windows x64, Linux x64 and arm64, macOS arm64 | Python 3.12 | Build it here. No PyPI release |
| Rust, for AlterSend | [`peerdrop-altersend`](../../crates/peerdrop-altersend/README.md) | A library in your process | [Linux, tagged source under Node](../protocol/compatibility/bridges.md#the-altersend-crate) | Rust 1.101 tested | In this repository, unreleased |
| Rust, for LocalSend, sendme or Magic Wormhole | [Three adapter crates](adapter-crates.md) | A library in your process | [What each one was tested with](adapter-crates.md) | Rust 1.92, compiled only, on 31 December 2026 | [`peerdrop-localsend`](https://crates.io/crates/peerdrop-localsend), [`peerdrop-sendme`](https://crates.io/crates/peerdrop-sendme), [`peerdrop-wormhole`](https://crates.io/crates/peerdrop-wormhole) |

Every package is `MIT OR Apache-2.0`. What they bring with them:

- **`peerdrop-local`** has no JavaScript dependencies. It needs the command.
- **`peerdrop-py`** needs `blake3`, `cryptography`, `iroh`, `pynacl` and `zeroconf`. `zeroconf` is `LGPL-2.1-or-later`, so read that license before you ship an app with it. `iroh` 2.0.0 calls itself alpha and has no wheel for an Intel Mac or for Windows on arm64, so the package does not install there. On Linux and macOS with Python before 3.13.8, an `atexit` handler that you register before you import `peerdrop_py` must not wait for a peer or an endpoint. iroh is stopped by then, so the wait never ends.

## Not supported

Nobody uses PeerDrop from these yet, so there is no package. [What to bind](../bindings.md#what-to-bind) says how to start one.

| Target | What is missing |
| --- | --- |
| Browser (npm) | The [web page](../../interop/web/README.md) works in Chromium, as WebAssembly in a worker. Its JavaScript interface belongs to that page and is not a package. Every transfer needs a relay, and [a download is `received`, not `saved`](../bindings.md#browsers) |
| Android (AAR, Maven) | A Kotlin wrapper, its [start-up with the Java context](../bindings.md#mobile-and-desktop-with-uniffi), and storage through [document providers](storage.md#platforms). A [trial app](../benchmarks/android.md) ran the command and paused transfers in the background |
| iPhone, iPad and Mac (Swift package) | A Swift wrapper and somebody with the devices. Nobody has tried iOS |
| Dart and Flutter | A Dart wrapper, and the two rows above for phones |
| Python on an Intel Mac or Windows on arm64 | An `iroh` wheel |

## Names on the registries

Looked up on 31 December 2026. Nothing is reserved, so a free name can go at any time.

| Registry | Taken by somebody else | Free |
| --- | --- | --- |
| npm | [`peerdrop`](https://www.npmjs.com/package/peerdrop), [`peerdrop-web`](https://www.npmjs.com/package/peerdrop-web) | `peerdrop-local` |
| PyPI | None | `peerdrop`, `peerdrop-py` |
| pub.dev | None | `peerdrop` |
| Maven Central | A search for `peerdrop` finds nothing | Maven names start with a domain that you own |

A Swift package has no registry. Apps take it from its Git address.

## What runs each night

The `sdk` job of the [package workflow](../../.github/workflows/package.yml) takes the command that it has just built and runs `scripts/sdk_package.py` on Windows x64, Linux x64, Linux arm64 and macOS arm64, with the oldest Rust, Python and Node.js of the table. On each one, new projects outside the checkout install the crate, the wheel and the TypeScript package. Rust, Node.js and Bun each send to the Python peer, are refused, are cancelled and fetch. The job also runs the TypeScript client against the released 0.1.0 command, and expects it to stop. It keeps the packages with their checksums in the `sdk-*` files of the run.

## Package trials

On 31 December 2026 the [`sdk` job](https://github.com/Today20092/peerdrop/actions/runs/52964212554) passed on Windows x64,
Linux x64, Linux arm64 and macOS arm64 with Rust 1.92.0, Python 3.12, Node.js 22.24.0 and Bun 1.5.0. Each
system made the same crate, wheel and TypeScript package, byte for byte. The
[record](../protocol/compatibility/trials/packages-4f8a531-ci.json) has the four reports with their checksums.
The two trials below came before it.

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

On the third send, the Python receiver answers yes and calls `Peer.cancel()`
as soon as the transfer starts. A stop before that, even together with the
yes, counts as a decline (§6.7, rule 7). The sender must print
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
Python uses the native iroh wheel in process, so a pure Python wheel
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
A transfer that started and failed or lost its answer also returns `unconfirmed`,
and your app cannot tell these apart. After either result, restore a compatible command
if needed and check the same ID in the same home before sending again.
See the [upgrade and rollback results](../protocol/compatibility/local-programs.md#nodejs-and-bun-after-a-rollback).

The client needs no native addon or JavaScript dependencies. Run this check
with the tools above plus pnpm, Node.js and Bun. `scripts/check.py` does not run the
live exchanges. Use the executable from this checkout.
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
The nightly run uses Node 22, the oldest version that the package names.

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
