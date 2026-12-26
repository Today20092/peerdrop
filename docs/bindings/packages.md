# Packages, and what each one was tested with

Nothing is on a package registry yet. [#41](https://github.com/Today20092/peerdrop/issues/41) prepares the Rust crate, and [#45](https://github.com/Today20092/peerdrop/issues/45) decides when to publish. This page says which package works today outside this repository.

| Target | Today | Remaining |
| --- | --- | --- |
| Rust library | `scripts/sdk_package.py` builds a separate program on the packed crate | Publishing |
| `peerdrop` command | Archives for Windows, Linux and macOS from `scripts/package.py`. A separate program exchanges files with it in `scripts/peerdrop-clean-room.sh` | Publishing the crate |
| Browser (WebAssembly) | The [web page](../../interop/web/README.md) of this repository | An npm package |
| Node.js, Bun | None | The interface, then a package |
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
It checks that a send to a share link fails, accepts a generated file once,
declines a second send and lets the Rust program fetch the saved file. It compares
the bytes at both destinations. Only the test directory receives files.

Look for `ok: true`, `send: saved`, `refused: true` and `fetch: saved` in the
JSON result. With `--out`, compare the two SHA-256 values in `report.json`
with the archives before reusing them. This tests a fresh install, without
claiming compatibility with an earlier release. Keep the previous pair of
archives and its dependency lock together for rollback. No registry name is
reserved. Python uses the native iroh wheel in process, so a pure Python wheel
alone cannot establish support for another OS or CPU.
