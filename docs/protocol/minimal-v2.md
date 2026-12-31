# First verified transfer with PeerDrop v2

Choose one job. Each one takes a new, empty folder, sends generated data and ends with a check that you can see. Paste the prompt into your agent, or run the commands yourself.

| Job | You need | Skill or guide of 0.3.2 | It worked when |
| --- | --- | --- | --- |
| [Move files](#move-files) | Linux, macOS or Windows. No compiler | [Command skill](https://github.com/Today20092/peerdrop/blob/v0.3.2/crates/peerdrop-cli/skill/SKILL.md) | The reply says `arrived` and the files are equal |
| [Put a peer into a Rust app](#put-a-peer-into-an-app) | The command, Rust 1.92 or later and a C compiler | [Rust library](https://github.com/Today20092/peerdrop/blob/v0.3.2/crates/peerdrop/README.md) | Your program prints `arrived: true` and the files are equal |
| [Write your own peer](#write-your-own-peer) | Git and [uv](https://docs.astral.sh/uv/) | [Implementation skill](https://github.com/Today20092/peerdrop/blob/v0.3.2/skills/implement-peerdrop/SKILL.md) | The kit passes the good peer and fails the broken one |

The commands use version 0.3.2 of the command, the library and the kit. They are written for a shell on Linux or macOS. On Windows, use [the install line for PowerShell](../commands.md#install-the-command) and Git Bash for the rest. Nobody has run these exact lines on Windows yet.

**What is released.** The `peerdrop` command, the Rust library and the baseline of protocol 2.0 with its seven capabilities. **What is a draft.** The [host interface](../bindings/application.md), the [local child process](../bindings/stdio.md) and every [experiment](../extensions.md). The [Python, Node.js and Bun packages](../bindings/packages.md) are local examples. Go, Dart, Swift and Kotlin have no package.

## Move files

```text
Send one generated file with the peerdrop 0.3.2 command, in a new empty folder.
Read first: https://raw.githubusercontent.com/Today20092/peerdrop/v0.3.2/crates/peerdrop-cli/skill/SKILL.md
Follow "Move files" in https://peerdrop.usewaft.app/docs/first-transfer.md
Pass inbox.secret by name and leave it unread. Stop and ask me on a refusal or confirm_copy.
Report the state, the result of cmp and the output of peerdrop check.
```

Install the command:

```sh
curl -fsSL https://github.com/Today20092/peerdrop/releases/download/v0.3.2/install.sh | PEERDROP_VERSION=0.3.2 sh
```

Start a receiver in a new folder. It has its own home, so your real transfers stay apart. It keeps running:

```sh
mkdir peerdrop-test && cd peerdrop-test
PEERDROP_HOME="$PWD/receiver" peerdrop serve --local
```

When it prints `ready`, open a second terminal in the same folder:

```sh
PEERDROP_HOME="$PWD/receiver" peerdrop token create --into inbox --expires 1h --uses 1 --link-file inbox.secret
export PEERDROP_HOME="$PWD/sender"
head -c 1024 /dev/urandom > sample.bin
peerdrop send sample.bin --to inbox.secret --local --id first
cmp sample.bin inbox/sample.bin
```

Expect `"state": "arrived"` with one `saved` item. `cmp` prints nothing when the files are equal.

**Check it.** Ask the receiver again. This sends no file, and it is also the first step after an interruption:

```sh
export PEERDROP_HOME="$PWD/sender"
peerdrop check first
```

Expect `arrived` again.

**Interrupt it.** This sends 20 MB slowly, kills the sender after two seconds and then goes on with the same ID:

```sh
PEERDROP_HOME="$PWD/receiver" peerdrop token create --into inbox --expires 1h --uses 1 --link-file big.secret
export PEERDROP_HOME="$PWD/sender"
head -c 20000000 /dev/urandom > big.bin
peerdrop send big.bin --to big.secret --local --max-rate 4M --id big &
sleep 2; kill -9 $!
peerdrop check big
peerdrop retry big
cmp big.bin inbox/big.bin
```

Right after the cut, `check` can say `active` or name a `recovery`. After `retry`, expect `arrived` and equal files. If a reply has a `recovery` field, do what it says with the same ID. A new ID can make a second copy. At `confirm_copy`, stop and ask the person who owns the files.

Next: [send between two computers](../commands.md#send-files-to-a-program).

## Put a peer into an app

This is the way for Rust. For another language, [start the command from your app](../bindings.md): the job above is then the whole transfer.

```text
Add file transfer to a new Rust program with the peerdrop 0.3.2 crate, in a new empty folder.
Read first: https://raw.githubusercontent.com/Today20092/peerdrop/v0.3.2/crates/peerdrop/README.md
Follow "Put a peer into an app" in https://peerdrop.usewaft.app/docs/first-transfer.md
Pass app.secret by name and leave it unread. Publish nothing.
Report a failed build and a failed transfer separately. Report the output, the exit codes and cmp.
```

Keep the receiver of the first job running. In its second terminal, make a program from [the example](https://github.com/Today20092/peerdrop/blob/v0.3.2/crates/peerdrop/examples/swap.rs):

```sh
cargo new app
cargo add --manifest-path app/Cargo.toml peerdrop@0.3.2
cargo add --manifest-path app/Cargo.toml tokio@1 --features macros,rt-multi-thread
curl -fsSL -o app/src/main.rs https://raw.githubusercontent.com/Today20092/peerdrop/v0.3.2/crates/peerdrop/examples/swap.rs
```

Then send with it:

```sh
PEERDROP_HOME="$PWD/receiver" peerdrop token create --into app-inbox --expires 1h --uses 1 --link-file app.secret
cargo run --manifest-path app/Cargo.toml -- send app.secret sample.bin
cmp sample.bin app-inbox/sample.bin
```

Expect `arrived: true`. Keep `app/Cargo.lock`: it records the versions that you tested.

**Check it.** The link allowed one transfer. Run the same program again:

```sh
cargo run --manifest-path app/Cargo.toml -- send app.secret sample.bin
```

Expect `arrived: false` and exit code 1. `app-inbox` still holds one file.

Stop the receiver with Ctrl-C and delete the folder. Next: [the library guide](../../crates/peerdrop/README.md), or [the routes for web, mobile and C](../bindings.md).

## Write your own peer

```text
Learn the PeerDrop 0.3.2 verification kit before you write a peer.
Read first: https://raw.githubusercontent.com/Today20092/peerdrop/v0.3.2/skills/implement-peerdrop/SKILL.md
Follow "Write your own peer" in https://peerdrop.usewaft.app/docs/first-transfer.md
Run the good peer, the broken one and the good one again. Explain the failure from its report.
Leave the kit and the fixtures unchanged. One passing check does not pass the role.
```

Get the documents, the test vectors and the kit of the release:

```sh
git clone --branch v0.3.2 https://github.com/Today20092/peerdrop
cd peerdrop
```

Run one check three times. The middle peer is broken on purpose and exits with code 1:

```sh
uv run --frozen --project interop/python python interop/python/kit.py --role minimal-sender --only scenario.a_file_is_sent -- python interop/python/adapters/python_peer.py
uv run --frozen --project interop/python python interop/python/kit.py --role minimal-sender --only scenario.a_file_is_sent -- python interop/python/tests/broken_peer.py wrong_trailer
uv run --frozen --project interop/python python interop/python/kit.py --role minimal-sender --only scenario.a_file_is_sent -- python interop/python/adapters/python_peer.py
```

Expect `pass`, `fail`, `pass` for `scenario.a_file_is_sent`. The verdict of a pass is `partial`, because `--only` runs a part of the role. The broken peer sends 32 zero bytes as the digest. Its report has the `test_id`, `spec_section`, `expected`, `actual` and the `next_command` that runs this one check again.

**Check your peer.** Write [an adapter](conformance.md#write-an-adapter) and put it after `--`. Remove `--only scenario.a_file_is_sent` to check the whole role, then go through `by_hand` in the report.

To check a receiver after a crash, run this. The adapter must reuse a kept part and finish the file:

```sh
uv run --frozen --project interop/python python interop/python/kit.py --role minimal-receiver --only recovery.a_partial_file_is_used_after_a_crash -- python interop/python/adapters/python_peer.py
```

Work from the [specification](peerdrop-v2.md#11-the-smallest-peer), the [schema](schema/peerdrop-v2.schema.json) and the [vectors](fixtures). To test whether an agent can do it from these alone, use the [independent build trial](agent-build-trial.md).

## The seven steps for a minimal peer

Use a shared [binding](conformance/profiles.md) with authenticated identities. On iroh use ALPN
`/peerdrop/2`. Apply [route policy](peerdrop-v2.md#5-route-policy) before lookup and on the
connection. Baseline peers send `"capabilities": []`. Omit all seven optional capabilities and all
experiments, and refuse [their fields](peerdrop-v2.md#43-capabilities). Stop before the offer if a required feature is unavailable.

1. Open control stream 0 and immediately send `hello`. A frame is a four-byte big-endian length
   followed by one UTF-8 JSON object. Check the length before allocation, at most 4,096 bytes
   for greetings. Reject duplicate known fields, missing required fields and invalid integers.
2. The acceptor validates and answers `hello`. Use the smaller [limits](peerdrop-v2.md#45-limits).
3. Send an `offer` with unique transfer ID and the file item. Keep addresses and local paths out.
4. Validate paths and bounds. Ask for consent. Send `accept` for selected items or `decline`
   without taking bytes. Do not retry a refusal automatically.
   Only `busy` invites another try, with growing waits, and `route_policy` one when the network
   changes. The answer can also be `complete`, when an earlier attempt settled everything.
5. Open one unidirectional stream per accepted file within the limit. Write the [header](peerdrop-v2.md#71-header),
   bytes, 32-byte BLAKE3 digest and normal end. Handle progress, cancellation and deadlines.
6. Verify length, digest and end before publishing. A short stream or bad trailer cannot succeed.
   Send [complete](peerdrop-v2.md#68-complete-and-results) with one result per item.
   Reserve `saved` for durable storage with its final name. A verified handoff is `received`.
7. Once it has the result the sender closes with code 0. Missing confirmation means uncertainty.

A minimal receiver must also answer [probe](peerdrop-v2.md#102-the-local-network) on its own
connection, without a hello, with a profile or refusal. Discovery advertising is optional.

## Check JSON before the schema

Start with a payload already limited by [§3.1](peerdrop-v2.md#31-framing). Once a decoder
has folded two names or turned `-0` into zero, a schema cannot recover the original spelling.
Try the [JavaScript with TypeScript checks](../../interop/lexical/frame.mjs),
[Python](../../interop/python/tests/test_v2_contract.py), [Go](../../interop/lexical/frame.go),
[Dart](../../interop/lexical/frame.dart) and [Swift](../../interop/lexical/frame.swift) readers.
They use standard libraries. They apply the known-field rules to every key in these test
messages. A peer must ignore unknown fields and separately check field types, bounds and state.
These examples do not implement a transport.

```sh
uv run --frozen --project interop/python pytest -q -rs interop/python/tests/test_lexical.py
```

The test removes the checked four-byte prefix, then gives each installed reader the
same [valid and raw payloads](fixtures/control-v2.json) plus boundary cases. Base64 lines
are only the test input. A skipped runtime has no result. With Node, Bun, Go, Dart and
Swift on the path, expect six passes including Python.
