# Versions and compatibility

**The command is released as a preview.** [The releases](https://github.com/Today20092/peerdrop/releases) hold it for Windows, Linux and macOS. The Rust library is not on crates.io yet. The version number does not change with each commit, so name the commit if you built it yourself.

Three things have versions of their own. A new version of one does not mean a new version of the others.

| What | Its version | Today |
| --- | --- | --- |
| The protocol between two peers | A whole number, in `/peerdrop/1` and `/peerdrop/2` | 1 is frozen. 2 is a draft |
| The Rust library, `peerdrop` | [Cargo's rules](https://doc.rust-lang.org/cargo/reference/semver.html) | `0.2.0`, available by Git tag |
| The command, `peerdrop-cli`, and its JSON output | `peerdrop --version` | `0.2.0`, a preview |

## Publish a release

A tag on GitHub publishes the command. Nothing goes to crates.io.

1. Raise the command and library versions in their Cargo manifests by the rules below. Update the command's library requirement, the lockfile and this table, then merge.
2. Tag that commit on `main`. The message of the tag becomes the notes: what changed, on the wire too, and what to do about it.
   ```sh
   git tag -a v0.2.0 && git push origin v0.2.0
   ```
3. The `package` workflow builds and tries the archive of every system. Only if all pass does it publish them, with the two installers. Done when `gh release view v0.2.0` shows 12 files.

If a release is broken, delete it with `gh release delete`, so that the installers go back to the one before, and publish the fix under a new number.

## Registry release checklist

1. From the reviewed commit, run `python scripts/check.py --force` and
   `cargo package --locked -p peerdrop -p peerdrop-cli`. Check the packaged
   discovery test on Windows, Linux and macOS and the archive exchange in
   the package workflow. Keep the release checksums with the support matrix.
2. After owner approval, publish `peerdrop` first. Wait for its version to
   resolve from the registry. Build the example from a fresh project using
   that version without a patch. Dry-run `peerdrop-cli` against that library,
   then publish the CLI and verify a clean install before announcing it.
3. If a check fails, stop the remaining steps. Withdraw affected archives,
   warn users, and yank broken crate versions in reverse dependency order.
   A yank does not repair existing lockfiles. Identify the last good version
   or Git commit and ship fixes under new version numbers.

## The protocol

**Version 1 is frozen.** A program that speaks it today will work with later programs. [What may still change](protocol/peerdrop-v1.md#7-version-1-and-later) is in its specification.

**Version 2 is a draft until the release of 2.0.** A commit may change any rule, and the name `/peerdrop/2` stays the same. So two programs from different commits may fail together. To see which draft a program was checked against, compare `contract_blake3` in the [compatibility reports](protocol/compatibility/README.md). It is a digest of the specification, the schema, the rules and the test data.

After the release of 2.0:

- Version 2 is frozen in the same way as version 1.
- A new feature must be a new capability, which a peer without it ignores. [The way in](extensions.md) is the same for everybody.
- A change that makes two version 2 peers fail together needs version 3, with a new name on the wire.

## The Rust library

Before `1.0.0`, a change that can break your build raises the middle number, such as `0.1.0` to `0.2.0`. Every other change raises the last number. The same holds for a newer minimum version of Rust, which can also break your build.

Cargo does not see a change in behaviour on the wire. The notes of a release must name each one.

**New variants and fields may come in any release.** So that your app keeps building when they do:

- A type marked `#[non_exhaustive]` may get a new variant or field. In a `match` on such an enum, keep a `_` arm. To make a `Link` or an `Accepted`, call `Link::new` or `Accepted::new`, then set the fields you need.
- A settings type, such as `NodeOptions`, `SendOptions`, `FetchOptions` or `FolderOptions`, may get a new field with a default. Make it with `..Default::default()`, or set its fields on `Default::default()`. Do not list every field.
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
