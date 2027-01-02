# Versions and compatibility

The [GitHub releases](https://github.com/Today20092/peerdrop/releases) contain the command and checksums for Windows, Linux and macOS. When building from source, record the commit as well as the version.

For example, both 0.3.2 and 0.3.3 speak protocol v2.0. A faster transfer or a Windows fix can change the package version while peers keep using the same rules.

| What needs to work together | What to check | Current value |
| --- | --- | --- |
| Two peers | [Protocol](#the-protocol) and capabilities both peers offer | `/peerdrop/1`, which is frozen, and `/peerdrop/2`, which is stable |
| A Rust project and its dependencies | [Rust library](#the-rust-library), command package and Git tag | `peerdrop` and `peerdrop-cli` 0.3.3, tag `v0.3.3` |
| An app and the command it runs | [Command replies and saved transfers](#the-command-and-its-json) | JSON `v: 1`, record requirements in `needs` |
| An app and an [adapter crate](bindings/adapter-crates.md) | Each adapter has its own version | [Versions in this checkout](#kit-and-reports) |
| A peer and the tests used to describe it | [Verification kit and packages](#kit-and-reports) | Kit 1.1.0, `report_version` 1 |
| A web page and the source it describes | [Website](#website) | Git commit and Cloudflare deployment |

## Choose a version

Use a [Conventional Commit](https://www.conventionalcommits.org/) title for the pull request. The squash merge keeps that title. Before 1.0.0, choose the larger increase required by either package and give both the same version.

| Example change from 0.3.3 | Example title | Next release |
| --- | --- | --- |
| Fix, speed improvement or compatible addition | `fix(cli): retry a lost connection` or `feat(cli): add a progress event` | 0.3.4 |
| An app must change its code, compiler or handling of command output | `feat(cli)!: replace a command option` | 0.4.0 |
| Only the website changed | `docs(site): clarify when to approve a file` | Deploy the site |

A change that prevents two released peers from exchanging files needs a separate protocol decision. A package version bump alone cannot make that change compatible.

## Move to version 2

1. Keep the previous executable and lockfile. Stop the old process before switching. For the command, check `peerdrop --version` and `peerdrop describe` on the machine that will run it. For Rust, pin the library and run [the swap example](../crates/peerdrop/examples/swap.rs) with a disposable folder.
2. A version 1 peer can stay on version 1. `peerdrop serve` answers both. Add `--protocol 1` when creating a link for a peer that only reads version 1. Use a new version 2 link for version 2. Keep the original link private and never edit its version by hand.
3. A peer built from a draft should run the [verification kit](protocol/conformance.md#check-a-version-2-peer) against the files of a release. The wire name alone cannot identify a draft. Check [version 2 support](support.md) before relying on a particular device or browser.
4. If a transfer stopped, run `peerdrop check ID` with its original delivery ID before retrying. Keep the transfer records and partial files. For a rollback, stop the new process and restore the previous executable and dependency lock. Version `0.1.0` ignores unknown requirements and uses the same `~/.peerdrop` folder by default. Before running it, set `PEERDROP_HOME` to a separate, empty folder. Version `0.2.0` speaks a draft of version 2. Roll back both peers together or create a fresh `--protocol 1` link for a mixed pair. To try `0.2.0` separately, give the [installer](commands.md#install-the-command) both `PEERDROP_VERSION=0.2.0` and `PEERDROP_INSTALL_DIR` set to a new folder. Run the executable in that folder by its full path. If `list` reports an unreadable ID or a check returns `io`, switch back to the newer program and check that ID. Starting a second delivery can duplicate a file.

## Publish a release

Only the owner merges a release pull request. This includes requests from `release-plz`, the tool that proposes version changes. Keep auto-merge off. Verify the versions, the command's dependency, `Cargo.lock`, test evidence, upgrade instructions and rollback plan before merging. A release proposal by itself publishes nothing.

The [release proposal workflow](https://github.com/Today20092/peerdrop/blob/main/.github/workflows/release-pr.yml) runs on pushes to `main` once a maintainer configures a GitHub App for this repository. Give the app write access to contents and pull requests only. Store its client ID in the `RELEASE_PLZ_CLIENT_ID` repository variable and its private key in the `RELEASE_PLZ_PRIVATE_KEY` Actions secret. The app lets the proposal's checks start without manual approval. Leave the variable unset to keep proposals off. The workflow has no registry credentials. Publication still follows the checklist below.

An annotated tag on GitHub starts publication of the command archives. The two crates use the [registry checklist](#registry-release-checklist) below.

1. Raise the command and library versions together. Update the command's library requirement and `Cargo.lock`. The bot also runs `uv run --frozen --project interop/python python interop/python/release_docs.py` to refresh both crate READMEs, the version tables, package example, [first guide](protocol/minimal-v2.md), comparison page and [dashboard](protocol/compatibility/dashboard.md). Run it yourself for a manual release. Review the resulting diff and checks before merging.
2. Replace `VERSION` with the new package version. Write the release notes in `../peerdrop-VERSION.md`, including any changes on the wire and how to upgrade or roll back. Tag the merged commit on `main`. GitHub uses the tag message as the release notes. Use `--cleanup=verbatim` to preserve Markdown headings.
   ```sh
   git tag -a --cleanup=verbatim -F ../peerdrop-VERSION.md vVERSION && git push origin refs/tags/vVERSION
   ```
3. The `package` workflow builds and tries the archive of every system, and refuses stale compatibility reports. Only if all pass does it publish them, with the two installers. Done when `gh release view vVERSION` shows 12 files.

If a release is broken, withdraw the affected archives and follow the registry checklist below for any published crates. Removing the GitHub release makes the latest installer use the preceding release. For `0.3.3` that is `0.3.2`, which speaks the same protocol. Rolling back `0.3.0` to `0.2.0` returns to the draft. Publish the fix under a new version and keep the old tag intact.

## Registry release checklist

1. From the reviewed commit, run `uv run --frozen --project interop/python scripts/check.py --force` and
   `cargo package --locked -p peerdrop -p peerdrop-localsend -p peerdrop-sendme -p peerdrop-cli`. Check the packaged
   discovery test on Windows, Linux and macOS and the archive exchange in
   the package workflow. Keep the release checksums with the support matrix.
2. After owner approval, publish `peerdrop` first. Wait for its version to
   resolve from the registry. Build the example from a fresh project using
   that version without a patch. Then publish every
   [adapter crate](bindings/adapter-crates.md) that `peerdrop-cli` depends on and
   whose version is not on crates.io yet, and wait for each the same way.
   crates.io refuses a version it already has. Compare each adapter with its
   published source first. If its code or its `peerdrop` requirement changed, raise
   its version, and raise the command's requirement if the command needs the
   change. Run `cargo package -p ADAPTER` on its own: it builds against the
   published `peerdrop`. If that fails because an API is missing, raise the
   adapter's `peerdrop` requirement to the new version. Do all this before you publish
   `peerdrop`.
   Dry-run `peerdrop-cli` against the published crates, then publish the CLI
   and verify a clean install before announcing it.
3. If a check fails, stop the remaining steps. Withdraw affected archives,
   warn users, and yank broken crate versions in reverse dependency order.
   A yank does not repair existing lockfiles. Identify the last good version
   or Git commit and ship fixes under new version numbers.

## The protocol

**Version 1 is frozen.** A program that speaks it today will work with later programs. [What may still change](protocol/peerdrop-v1.md#7-version-1-and-later) is in its specification.

**Version 2 is stable, not frozen** (owner, 2027-01-01). Its text can improve, and programs that speak it today go on working. Three kinds of change are possible:

| Change | How it is made | What a released peer notices |
| --- | --- | --- |
| A fix that released peers work with: a clearer sentence, a new optional field, or a limit that was missing and that no released peer exceeds | A [revision of the text](#revise-version-2) | It goes on working |
| A new feature | A new capability. [The way in](extensions.md) is the same for everybody | Nothing. It doesn't list the capability, so nobody uses the feature with it |
| A change that makes two version 2 peers fail together | Version 3, with a new name on the wire. Only the owner decides this | It can't use version 3. A newer program should go on speaking version 2 too |

The [specification](protocol/peerdrop-v2.md), [schema](protocol/schema/peerdrop-v2.schema.json), [rules](protocol/conformance/rules-v2.md) and [test vectors](protocol/fixtures) travel together. The promise covers the baseline and the seven capabilities in §4.3. The [experiments](extensions.md) and their vectors may change. A [compatibility report](protocol/compatibility/README.md) identifies the inputs with `contract_blake3`. The kit hashes the specification, schema, rules and every `*-v2.json` vector file. Even an edit to experimental vectors changes that digest. Earlier drafts used the same `/peerdrop/2` name. A draft implementation may disagree with the release.

At the `v0.3.0` tag, `contract_blake3` is `4bd5b7981a183a0663c3e8f174b80640c66789b5633cd430b8a9a821d5231f83`.

The last reviewed inputs have `contract_blake3` `132f1b07386cf53305852408d12f94325111c855e9406a8063935bda692c2daf`. Since `v0.3.0` they add the signed statements of the experiment `x-peerdrop-hold`, the messages that give and withdraw permission or ask for room, the rules for sealing and opening a file locally, encrypted hand-off through `held`, the pickup by the recipient, and a copy on standby while the sender tries directly. These changes cover §11.11, its conformance rule, its vectors and its reserved name. They also add one vector of `x-relay-list`, which refuses an entry written as a list. The experiment `x-rendezvous` is new, with §11.12, its vectors and its reserved names, and an entry of `x-relay-list` may have `roles`, which never make it invalid. Sections 11.2 and 11.3 now point to the draft TCP binding, and `x-lan-tcp` is reserved for its pairing field. After a review, the same sections say more exactly who a spoken code invites, which processes count its guesses together, whose clock counts its time, that the initiator has three shares for each purpose, who answers a `probe` meanwhile, and how labels are compared. After a second review, §11.11 says what a recipient does when its clock ran ahead, what several processes on one store share, and that the app has to notice a restored store. No message, field or vector changed with either. The vectors of `x-peerdrop-hold` now also cover the upload of a held file to its holder and the commit of it. §11.11 also says that one attempt for each upload runs at a time, over all processes on one store, and that another gets `busy`. §11.12 says that a volunteer whose name gets no answer in a short time has failed, and costs neither the volunteers already found nor the time to ask them. §11.13 is new and §11.3 points to it: receive grants, an experiment that only the receiver knows about, with nothing on the wire. §11.12 also says that the caller reaches a relay of a hint only at the addresses that it checked, drops such relays when it uses a proxy, and asks no lookup service, and its vectors refuse four more hints. After that it says that a listener registers first at volunteers in other networks than the relay of its hint, and its vectors give that order. §11.4, also an experiment, says that a sender leaves an execute bit out for a peer that does not take one, tells its person, and sends the file, where it stopped before; a link still stops it. It also no longer names a paired peer as one whose offer needs no question, which §11.3 never said. Its vectors have more wrong values of `x-exec`, and `false` without the capability, and the kit runs them under a rule of its own. The mode cases also check that execute permission follows read permission even on a file that already had execute bits. After the second AI review of spoken codes and pairing, §11.2 says that a code invites no `fetch`, that a share which is no good point uses no guess, and that an initiator keeps a hash of `w` for 24 hours. §11.3 says that a link's secret is proved only over a `challenge`, and that an acceptor without a person uses it up in one atomic step. No message, field or vector changed with that, and every peer since 0.3.0 sends a `challenge`. §11.13 now says that “from anywhere” needs the person's yes after four warnings, and that the receiver's route policy still applies. The baseline changed in six places. §3.4 recommends 60 s, not 30 s, for the header of a data stream, and says that a late one stops only its own stream. §9.1 recommends that a receiver waits up to 15 s, not 6 s, before it refuses a stranger of whose connection no path is listed, and §6.4 names that time too. §8.4 says more exactly that the limits of a token count over all processes that share a store, as §11.2 does for codes. §9.4 says the same of the one attempt at a delivery, and §9.3 that nobody forgets a delivery meanwhile. §10.2 says that a reader still dials a nearby peer that shows a higher version. §11.12 now also says what a listener does when it finds the address of only one of its relays. After the second AI review it says that a volunteer takes the place of one network for each address family and is reached only there, when one holder of a hint is enough, and that an entry which ends is not used again. The shared vectors cover the networks and holder counts. Each peer tests expiry separately. §11.12 then adds the directory of one group, which a person chooses in place of the volunteers: where it is asked, the field `access`, the reason `denied`, the order of its checks, and what each route policy allows before any request. Its vectors have a part of their own for it, `directory`, and the answers of a volunteer stay as they were. §4.4 and §11 then say when an app may turn an experiment on for its people, and §9.6 when it may reuse what a paired peer sent before. That changes who decides, not what a peer does: every vector and every default stays. §11.11 now has rules for several copies of one file at different holders, and says that a "no" of the recipient's person counts for every copy, so later copies are answered without a question. It also says that a slow holder can hold up the other ways, and what a holder can tell from a quick result. No message, field or vector changed with that. No message, field or vector of the baseline changed, and peers of 0.3.1 and 0.3.2 work with the new ones: a sender of those waits at least 30 s for each answer that this can delay. §11.11 says which limits an app may set for unknown senders, in place of the fixed ones, and its vectors cover them. Without an app that sets them everything stays as it was, and no message or field changed.

CI compares the current inputs with this second value. If it changes, inspect the changes to the specification, schema, rules and vectors. Keep the tag's original digest. For a permitted extension, document the new digest and its scope, update the test to use the reviewed revision, regenerate the vectors and run the compatibility comparison. That pull request carries no new compatibility reports. [Make the reports again](protocol/compatibility/README.md#make-the-reports-again) says what it carries instead, and how to refresh the reports later from CI.

The [package workflow](https://github.com/Today20092/peerdrop/blob/main/.github/workflows/package.yml) refuses a release when a committed report's `contract_blake3` differs from the current digest. A new digest alone says nothing about whether an old peer still works.

### Revise version 2

A released peer is one that comes from 0.3.0 or later, or that another project built from the text of such a release. A change is a revision only if all of these are true:

- A released peer still sends to, and receives from, a peer that follows the new text.
- Every message that a released peer can send stays valid and keeps its meaning. So does every code.
- A new field is optional. Nothing fails when the other peer leaves it out or ignores it.
- A rule that protects a person or a file is never weaker than before.

A revision may ask more of a peer than the text did before, for example one more check before it saves a file. A released peer that lacks the check still exchanges files.

To make one, change the specification, schema, rules, vectors and both peers together. Add a row below with the date, the sections and the change. The tests exchange files with earlier releases and add unknown fields to every message. Peers of other projects count too, and nobody can see all of them. So if you are not sure that a change passes the list above, for example that no peer exceeds a new limit, ask the owner first.

The name on the wire stays `/peerdrop/2`, and no message says which revision a peer follows. A peer finds out what the other one can do from its capabilities. To name an exact text, use its `contract_blake3`.

| Date | Sections | Change |
| --- | --- | --- |
| 2026-12-29 | All | The first text of version 2.0, in `v0.3.0` |
| 2027-01-01 | §6.4, §8.4, §9.1 | A receiver should wait up to 15 s, not 6 s, before it refuses a stranger of whose connection no path is listed. The limits of a token count over all processes that share a store ([#595](https://github.com/Today20092/peerdrop/pull/595)) |
| 2027-01-01 | Status, §9.3, §9.4, §10.2 | The status says stable. One attempt per delivery runs at a time over all processes that share a store, and none of them forgets that delivery meanwhile. A reader still dials a nearby peer that shows a higher version than it knows ([#592](https://github.com/Today20092/peerdrop/issues/592)) |
| 2027-01-02 | §3.4 | A receiver should wait up to 60 s, not 30 s, for the header of a data stream. Every other first message keeps its 30 s ([#644](https://github.com/Today20092/peerdrop/issues/644)) |

The table leaves out changes to experiments.

## The Rust library

The minimum supported Rust version (MSRV) is 1.92, set by `rust-version` in the root `Cargo.toml`. A higher minimum breaks builds on the oldest supported compiler, so mark that pull request with `!` and name the new minimum in the release notes.

CI runs `cargo semver-checks --package peerdrop --package peerdrop-sendme` against their latest published versions. Each checker reads a limited set of rustdoc JSON formats. When updating the checker, check the Rust toolchain beside it in `check.yml`. The release bot skips this check, because it builds dependencies and the bot holds a token that can write to the repository. The other tests follow stable Rust.

A `!` in the title alone cannot pass that check. For a breaking Rust API change before 1.0, open a release pull request from your own branch for the owner to review. Include the code, both new versions, the updated lockfile and the [refreshed pages](#publish-a-release). The bot can replace changes on its `release-plz-*` branch when it updates a proposal.

The check covers the public Rust API changes the tool understands. Verify command output, stored records and transfers separately. Before shipping a new minor version, test the local clients against it and review their supported versions.

**1.0.0 requires the owner's decision.** First settle [the public transfer API](https://github.com/Today20092/peerdrop/issues/164) and [the Waft integration](https://github.com/Today20092/waft/issues/843). Decide whether to keep exposing types from the iroh networking library, such as the endpoint returned by `Node::endpoint`, or hide them behind PeerDrop types. Record which dependency upgrades can break a caller's build. The API check and the full release check must pass before graduation.

Cargo does not see a change in behaviour on the wire. The notes of a release must name each one.

**New variants and fields may come in any release.** So that your app keeps building when they do:

- A type marked `#[non_exhaustive]` may get a new variant or field. In a `match` on such an enum, keep a `_` arm. To make a `Link` or an `Accepted`, call `Link::new` or `Accepted::new`, then set the fields you need.
- A settings type, such as `NodeOptions`, `SendOptions`, `FetchOptions`, `FolderOptions` or `NearbyOptions`, may get a new field with a default. Make it with `..Default::default()`, or set its fields on `Default::default()`. Do not list every field.
- The types of version 1, in `peerdrop::wire`, do not change, as that version is frozen.

**A Cargo feature that starts with `unstable-` is outside all of this.** What it adds may change or go in any release, and `cargo semver-checks` leaves it out. Today those are `unstable-hold`, the signed statements, permission and reservation messages, local sealing, encrypted hand-off and pickup of [§11.11](protocol/peerdrop-v2.md#1111-holding-on-a-chosen-device-x-peerdrop-hold), `unstable-relay-certificate`, a relay's own certificate for an IPv4 address, `unstable-receive-grants`, [receive grants](protocol/extensions/receive-grants.md), and `unstable-rendezvous`, meeting by a code across networks ([§11.12](protocol/peerdrop-v2.md#1112-meeting-by-code-across-networks-x-rendezvous)).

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

**A new field that limits what a program may do with a transfer goes into `needs` too.** Transfers that use `--private-proxy-file` record `"needs": ["private_proxy_file"]` so an older command cannot retry without the proxy. From 0.2.0 on, an unknown requirement makes the whole record unreadable. Do not use 0.1.0 on a newer home. It ignores unknown fields, including `needs`, and drops them when it saves the record.

These are for people, and may change at any time: the text in `message`, what goes to stderr, and `--help`. The options of an experiment, such as `--experimental-code`, may also change at any time.

### An app that runs the command

An app may run `peerdrop` as a separate process, also called a sidecar. Prefer the version tested with the app. To use a different build, check `--version` and `describe` before the first transfer. Allow lines of up to 1 MiB: a reply is one line, and `describe` is longer than the 64 KiB that some libraries read by default. Require JSON `v: 1` and the commands, options and recovery actions the app uses. Stop before changing a saved delivery if the program is outside the range tested by the app or it lacks a required operation.

For the private Node.js and Bun example, test stable 0.2.x and 0.3.x commands. Treat 0.1.0, prereleases and a new minor line as unsupported until tested. A program that speaks protocol v2 might still give your app unfamiliar command replies. See [package checks](bindings/packages.md).

## Kit and reports

The [verification kit](protocol/conformance.md), `peerdrop_kit`, is at 1.1.0. A new test can change the kit version. A change that breaks a reader of the report raises `report_version`, currently 1. Compare the contract digest and test coverage before comparing two results.

| [Other packages](bindings/packages.md) | Version in this checkout | How to use it |
| --- | --- | --- |
| `peerdrop-web` | 0.1.0 | WebAssembly for the browser demo |
| `peerdrop-py` | 0.1.0 | Build the Python reference peer locally |
| `peerdrop-local` | 0.3.3 | The private Node.js and Bun example takes the Rust library's version when packed |
| `peerdrop-localsend` | 0.1.1 | A Rust app can exchange files with LocalSend |
| `peerdrop-sendme` | 0.1.2 | A Rust app can exchange files with sendme |
| `peerdrop-wormhole` | 0.1.1 | A Rust app can exchange files with Magic Wormhole programs |

Each adapter speaks another program’s protocol and has its own version. The release proposal updates the adapter’s dependency on `peerdrop` when the library changes. It leaves the adapter’s version alone. Check its manifest and registry entry before telling an app which version it can install.

## Website

The site deploys continuously from `main`. Identify a build by its Git commit and Cloudflare deployment. The version in a download link identifies the package. Keep the install instructions, support table and examples in step with what users can install. Keep old test results tied to the versions that produced them.
