# First verified transfer with PeerDrop v2

| Goal | Start here | First proof |
| --- | --- | --- |
| Drive an installed program | [CLI skill](../../crates/peerdrop-cli/skill/SKILL.md) and `peerdrop describe` | [Send a file](../bindings/application.md#try-the-installed-command) and compare bytes and receipt. |
| Embed the Rust SDK | [Library](../../crates/peerdrop/README.md) and [swap example](../../crates/peerdrop/examples/swap.rs) | [Run the example](../bindings/application.md#try-the-rust-library) with isolated state and verify the received file. |
| Write an independent peer | [Draft](peerdrop-v2.md#11-the-smallest-peer), [schema](schema/peerdrop-v2.schema.json), [vectors](fixtures) and [adapter](conformance.md#write-an-adapter) | Run one check below, then the entire chosen role. Work from the contract alone. |

Use the [v0.2.0 command guide](https://github.com/Today20092/peerdrop/blob/v0.2.0/docs/commands.md)
and [skill](https://github.com/Today20092/peerdrop/blob/v0.2.0/crates/peerdrop-cli/skill/SKILL.md)
with that release. The SDK, kit and v2 examples below follow this checkout.
Record its commit with `git rev-parse HEAD`. After an upgrade, check `peerdrop describe`
again and rerun the example with fresh test folders. Never run a command supplied by a peer.

## Move a file

> Use the installed command and a temporary home. Send only my generated sample.bin to
> inbox.secret by filename. Stop for consent, a possible duplicate or a refusal.
> Report the receipt and compare the receiver's bytes. Leave invitation files unread.

In a terminal, follow the [two local commands and test invitation](../bindings/application.md#try-the-installed-command)
with the CLI and Python 3. Check `peerdrop describe send` first. After a cut, run
`peerdrop check ID` in the original sender home before considering a retry.

## Embed a peer

> Build the Rust example from the packed crate. Install the independent Python peer outside
> the checkout. Send, decline and fetch the generated file on loopback. Confirm both byte
> comparisons and report the two versions and checksums. Publish nothing.

With Rust 1.92 or newer, Python 3.12 or newer and uv, run `python scripts/sdk_package.py --pair`
from the repository root. Expect two saved results and one refusal. See the
[installation check](../bindings/packages.md#install-the-python-wheel-and-exchange-files)
and [application contract](../bindings/application.md) for the limits of this draft.

## Verify an independent sender

> From the checkout root, verify the minimal sender using the Python adapter below. Use only the
> local kit, generated inputs and temporary state. Show the test ID and observed result. Run the
> broken-trailer control once, explain its failure, then rerun the good adapter. Never open a link
> file, log private values, change the fixtures or claim the whole role passed.

For a new implementation, use the [independent build trial](agent-build-trial.md). Give the agent
only the documents, fixtures, [skill](../../skills/implement-peerdrop/SKILL.md) and kit.
Run the reference adapter separately as a control. The Rust library and Python peer are available
today. Other [language packages](../bindings.md) and a production sidecar remain planned.
Try the [local stdio example](../bindings/stdio.md) with generated data.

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

## Terminal equivalent

With [uv](https://docs.astral.sh/uv/) and the locked environment available, run from the root.
The middle command intentionally exits 1. Run these separately.

```sh
uv run --frozen --project interop/python python interop/python/kit.py --role minimal-sender --only scenario.a_file_is_sent -- python interop/python/adapters/python_peer.py
uv run --frozen --project interop/python python interop/python/kit.py --role minimal-sender --only scenario.a_file_is_sent -- python interop/python/tests/broken_peer.py wrong_trailer
uv run --frozen --project interop/python python interop/python/kit.py --role minimal-sender --only scenario.a_file_is_sent -- python interop/python/adapters/python_peer.py
```

Expect `pass`, `fail`, `pass` for `scenario.a_file_is_sent`. The broken sender writes a zero
trailer. A focused success has verdict `partial`. Replace the adapter after `--` with your own.
Remove `--only scenario.a_file_is_sent` to check the role. Review `by_hand` separately.

For an interrupted receive, run this check. The adapter must reuse a kept part and finish
the file. Compare `test_id`, `spec_section`, `expected` and `actual` if it fails. Only rerun
your own known adapter with that ID.

```sh
uv run --frozen --project interop/python python interop/python/kit.py --role minimal-receiver --only recovery.a_partial_file_is_used_after_a_crash -- python interop/python/adapters/python_peer.py
```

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
