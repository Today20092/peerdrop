# Versions and compatibility

The [GitHub releases](https://github.com/Today20092/peerdrop/releases) contain the command and checksums for Windows, Linux and macOS. When building from source, record the commit as well as the version.

Four things have versions of their own. A new version of one does not mean a new version of the others.

| What | Its version | Today |
| --- | --- | --- |
| The protocol between two peers | A whole number, in `/peerdrop/1` and `/peerdrop/2` | 1 and 2 are frozen |
| The Rust library, `peerdrop` | [Cargo's rules](https://doc.rust-lang.org/cargo/reference/semver.html) | `0.3.1` |
| The command, `peerdrop-cli`, and its JSON output | `peerdrop --version` | `0.3.1` |
| The [adapter crates](bindings/adapter-crates.md) `peerdrop-sendme` and `peerdrop-wormhole` | Cargo's rules, each crate for itself | `0.1.0` and `0.1.1` |

PeerDrop 0.3.1 uses the same frozen protocol v2.0 as 0.3.0. The Rust API and command are still on the 0.x release line. Their 1.0 milestone depends on [the public transfer API](https://github.com/Today20092/peerdrop/issues/164) and [the Waft integration](https://github.com/Today20092/waft/issues/843).

## Move to version 2

1. Keep the previous executable and lockfile. Stop the old process before switching. For the command, check `peerdrop --version` and `peerdrop describe` on the machine that will run it. For Rust, pin the library and run [the swap example](../crates/peerdrop/examples/swap.rs) with a disposable folder.
2. A version 1 peer can stay on version 1. `peerdrop serve` answers both. Add `--protocol 1` when creating a link for a peer that only reads version 1. Use a new version 2 link for version 2. Keep the original link private and never edit its version by hand.
3. A peer built from a draft should run the [verification kit](protocol/conformance.md#check-a-version-2-peer) against the frozen files. The wire name alone cannot identify a draft. Check [version 2 support](support.md) before relying on a particular device or browser.
4. If a transfer stopped, run `peerdrop check ID` with its original delivery ID before retrying. Keep the transfer records and partial files. For a rollback, stop the new process and restore the previous executable and dependency lock. Version `0.1.0` ignores unknown requirements and uses the same `~/.peerdrop` folder by default. Before running it, set `PEERDROP_HOME` to a separate, empty folder. Version `0.2.0` speaks a draft of version 2. Roll back both peers together or create a fresh `--protocol 1` link for a mixed pair. To try `0.2.0` separately, give the [installer](commands.md#install-the-command) both `PEERDROP_VERSION=0.2.0` and `PEERDROP_INSTALL_DIR` set to a new folder. Run the executable in that folder by its full path. If `list` reports an unreadable ID or a check returns `io`, switch back to the newer program and check that ID. Starting a second delivery can duplicate a file.

## Publish a release

An annotated tag on GitHub starts publication of the command archives. The two crates use the [registry checklist](#registry-release-checklist) below.

1. Raise the command and library versions in their Cargo manifests by the rules below. Update the command's library requirement, the lockfile and this table, then merge.
2. Replace `VERSION` with the new package version. Write the release notes in `../peerdrop-VERSION.md`, including any changes on the wire and how to upgrade or roll back. Tag the merged commit on `main`. GitHub uses the tag message as the release notes. Use `--cleanup=verbatim` to preserve Markdown headings.
   ```sh
   git tag -a --cleanup=verbatim -F ../peerdrop-VERSION.md vVERSION && git push origin refs/tags/vVERSION
   ```
3. The `package` workflow builds and tries the archive of every system. Only if all pass does it publish them, with the two installers. Done when `gh release view vVERSION` shows 12 files.

If a release is broken, withdraw the affected archives and follow the registry checklist below for any published crates. Removing the GitHub release makes the latest installer use the preceding release. For `0.3.1` that is `0.3.0`, which speaks the same frozen protocol. Rolling back `0.3.0` to `0.2.0` returns to the draft. Publish the fix under a new version and keep the old tag intact.

## Registry release checklist

1. From the reviewed commit, run `uv run --frozen --project interop/python scripts/check.py --force` and
   `cargo package --locked -p peerdrop -p peerdrop-localsend -p peerdrop-cli`. Check the packaged
   discovery test on Windows, Linux and macOS and the archive exchange in
   the package workflow. Keep the release checksums with the support matrix.
2. After owner approval, publish `peerdrop` first. Wait for its version to
   resolve from the registry. Build the example from a fresh project using
   that version without a patch. If `peerdrop-cli` depends on
   `peerdrop-localsend`, publish that crate next and wait for it the same way.
   Dry-run `peerdrop-cli` against the published crates, then publish the CLI
   and verify a clean install before announcing it.
3. If a check fails, stop the remaining steps. Withdraw affected archives,
   warn users, and yank broken crate versions in reverse dependency order.
   A yank does not repair existing lockfiles. Identify the last good version
   or Git commit and ship fixes under new version numbers.

## The protocol

**Version 1 is frozen.** A program that speaks it today will work with later programs. [What may still change](protocol/peerdrop-v1.md#7-version-1-and-later) is in its specification.

**Version 2 is frozen at 2.0.** The [specification](protocol/peerdrop-v2.md), [schema](protocol/schema/peerdrop-v2.schema.json), [rules](protocol/conformance/rules-v2.md) and [test vectors](protocol/fixtures) travel together. The freeze covers the baseline and the seven capabilities in §4.3. The [experiments](extensions.md) and their vectors may change. A [compatibility report](protocol/compatibility/README.md) identifies the inputs with `contract_blake3`. The kit hashes the specification, schema, rules and every `*-v2.json` vector file. Even an edit to experimental vectors changes that digest. Earlier drafts used the same `/peerdrop/2` name. A draft implementation may disagree with the release.

At the `v0.3.0` tag, `contract_blake3` is `4bd5b7981a183a0663c3e8f174b80640c66789b5633cd430b8a9a821d5231f83`.

- A new feature must be a new capability, which a peer without it ignores. [The way in](extensions.md) is the same for everybody.
- A change that makes two version 2 peers fail together needs version 3, with a new name on the wire.

## The Rust library

Before `1.0.0`, a change that can break your build raises the middle number, such as `0.1.0` to `0.2.0`. Every other change raises the last number. The same holds for a newer minimum version of Rust, which can also break your build.

Cargo does not see a change in behaviour on the wire. The notes of a release must name each one.

**New variants and fields may come in any release.** So that your app keeps building when they do:

- A type marked `#[non_exhaustive]` may get a new variant or field. In a `match` on such an enum, keep a `_` arm. To make a `Link` or an `Accepted`, call `Link::new` or `Accepted::new`, then set the fields you need.
- A settings type, such as `NodeOptions`, `SendOptions`, `FetchOptions`, `FolderOptions` or `NearbyOptions`, may get a new field with a default. Make it with `..Default::default()`, or set its fields on `Default::default()`. Do not list every field.
- The types of version 1, in `peerdrop::wire`, do not change, as that version is frozen.

## The command and its JSON

A script can rely on these:

- the names of commands and options
- the names of fields and events in the JSON output, and the type of each value
- every `reason`, and every exit code
- what any of these mean

`peerdrop describe` prints the commands, options, fields, reasons and exit codes as JSON. `crates/peerdrop-cli/tests/interface.json` records these names, and a test fails when one changes. After an addition, run that test with `UPDATE_INTERFACE=1` and read the diff. [ADR 0002](adr/0002-command-output-for-agents.md) says why the output looks as it does.

Before `1.0.0`, a change that removes or renames one of these raises the middle number, and the notes of the release say what to do. From `1.0.0`, it raises the first number.

**New fields, events and reasons may come at any time.** Your script must ignore a field or event that it does not know, and treat an unknown `reason` by the exit code.

**A delivery outlives the program's version.** Each transfer has a record in `~/.peerdrop`. From 0.2.0 on, the command keeps unknown fields when it saves a record. When it cannot read a record, it leaves the file as it is. Then `check`, `retry` and a send with that id stop with `io`, and `list` shows the id in `unreadable`. Go back to the newer version and run `peerdrop check ID`. Do not send the files again before that.

**A new field that limits what a program may do with a transfer goes into `needs` too.** `"needs": ["allowed_until"]` in a record says that only a program that knows `allowed_until` may act on it. From 0.2.0 on, an unknown requirement makes the whole record unreadable. No version writes `needs` yet. Do not use 0.1.0 on a newer home. It ignores unknown fields, including `needs`, and drops them when it saves the record.

These are for people, and may change at any time: the text in `message`, what goes to stderr, and `--help`. The options of an experiment, such as `--experimental-code`, may also change at any time.

## Kit and reports

The verification kit has its own version, and its reports have a `report_version`. A change that breaks a program that reads the reports raises `report_version`.
