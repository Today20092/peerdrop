# Text actions, thumbnails and push previews

Three decisions for [#171](https://github.com/Today20092/peerdrop/issues/171). The first is
built, off by default. The other two stay off, with experiments on generated data only. The
[extension process](../../extensions.md) still applies.

## 1. A hint for a saved text: built

The owner approved `x-text-intent` on 2026-12-27. Its rules are
[§11.10](../peerdrop-v2.md#1110-what-to-do-with-a-saved-text-x-text-intent). Text stays an ordinary
UTF-8 file, as in every other peer. The [LocalSend preparation metadata](https://github.com/localsend/protocol/blob/main/README.md#41-preparation-metadata-only)
and [Magic Wormhole text transfer](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/main/file-transfer-protocol.md)
suggested the shortcuts. Here the offer never holds the message itself.

| Part | Where |
| --- | --- |
| Rust sends it | `peerdrop::v2::from_text_as`, to a receiver that lists the experiment too |
| Rust receives it | `Host::metadata` lists it, and `Item::text_action` names the button for the saved bytes |
| Python | `Peer.metadata`, `push(..., intent=...)` and `v2.text_intent.action` |
| The buttons | Not built. Each app makes its own |
| The command | No switch. `--text` works as before, and a headless receiver only saves |

The [Python tests](../../../interop/python/tests/test_text_intent.py) also model a person who presses a
button, and a [JavaScript model](../../../interop/studies/intent.mjs) checks the same decisions with
another URL parser. Neither opens anything.

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_text_intent.py -W error
PYTHONPATH=interop/python uv run --frozen --project interop/python python interop/python/tests/test_text_intent.py | node interop/studies/intent.mjs
uv run --frozen --project interop/python python interop/python/kit.py --role full-peer --jobs 1 --only 'experiment.text_intent.*' -- python interop/python/adapters/python_peer.py
uv run --frozen --project interop/python python interop/python/kit.py --role full-peer --jobs 1 --only 'experiment.text_intent.*' -- python interop/python/adapters/peerdrop_cli.py "$CLI" "$VECTORS"
```

Set `CLI` to the command and `VECTORS` to its [vector helper](../../../crates/peerdrop-cli/examples/kit_vectors.rs).

### Ordinary files across two implementations

Set `CLI` to the [verified 0.1.0 executable](../compatibility/bridges/targets.json).
The [pair tests](../../../interop/python/tests/test_text_intent.py) run two
generated `message.txt` files through the existing v2 implementation, one
at a time. One contains non-ASCII text and a trailing newline. The other
contains a URL with a non-ASCII path under the reserved `.invalid` domain.

```sh
PEERDROP_CLI="$CLI" uv run --frozen --project interop/python pytest -q -W error interop/python/tests/test_text_intent.py -k unextended_peer
```

Python advertises no optional capabilities when receiving. When sending,
the [pair harness](../../../interop/python/pair_matrix.py) uses a persistent
session and needs only `multi_transfer`. Neither direction negotiates the
intent. For each file and direction, approval requires the exact
bytes and one saved result. Decline must return `user_declined` and leave
no file. All eight cases passed on Linux with the 0.1.0 CLI on 27 December
2026 UTC. These tests cover the file fallback. They do not test a browser,
clipboard or operating system action.

## 2. Measure before adding a decoder

[Today's fetch preview](../peerdrop-v2.md#115-previews-x-preview) sends the **original** small
file, including any metadata. It checks headers and never resizes. To reproduce the baseline run
`uv run --frozen --project interop/python python interop/python/bench_preview.py`.

On 2026-12-26, Ubuntu x86-64, i5-4460, Python 3.15.3, base `00b94cc`, each row used one
warm-up and 64 sequential reads. Time includes an in-memory file open on an executor, header
checks, base64, frame encoding, parsing and receiver checks. The peak is a separate single
request measured with `tracemalloc`. It excludes native buffers, process memory, disk, network,
image decoding and rendering. The [fixtures](../fixtures/preview-v2.json) include **headers**
and padding that need not form decodable pictures.

| Input | Bytes | Framed bytes | Median µs | p95 µs | Peak Python bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| One-pixel PNG | 67 | 199 | 133.1 | 225.5 | 8,440 |
| JPEG | 55 | 186 | 165.4 | 215.4 | 8,416 |
| WebP | 38 | 162 | 144.2 | 189.6 | 8,384 |
| Padded PNG | 40,960 | 54,723 | 547.3 | 599.5 | 371,980 |

**Defer generation.** A proposed thumbnail trial needs a separate capability and a killable
worker. Start with these ceilings, then measure them on constrained devices.

* One regular, authorized, seekable file. Read at most 8 MiB, reject a larger declared size
  before opening and stop on source change. Require one complete still JPEG, PNG or WebP
  with matching dimensions, each side ≤4,096 and total ≤4,194,304 pixels. Reject multiple
  frames, animation, SVG, HTML, malformed streams and trailing content. Use only the selected
  decoder in an isolated process without network or access to other files.
* Cap that process at 64 MiB total, 250 ms of CPU and 2 s elapsed. One worker per sender,
  one outstanding request per session. Count work from the first read, including failures,
  until the process exits. Refuse work when a limit cannot be enforced.
* Re-encode only pixels to a still PNG of at most 256×256 and 40,960 bytes. Strip EXIF,
  embedded thumbnails, location, profiles, comments and original names. Independently check
  the output. Never fall back to disclosing the original. Per session cap attempts at 8,
  source bytes at 32 MiB, CPU at 1 s and output bytes at 256 KiB, whichever runs out first.
* Show a file without a thumbnail on any refusal, cancellation or timeout. Before promotion
  measure peak resident memory and p50/p95 time under concurrent requests, decoder failure
  and a slow disk. Test the exact ceilings and one past each one in both peers and the kit.

## 3. Keep push previews separate

**Defer.** Push has no fetch authorization. Even if both peers enable the existing experiment,
a push preview request is malformed before the first read. A future push design would need
the sender to opt in per offer and the receiver to opt in before receiving any image bytes.
Review unsolicited content, the set of visible items, cancellation, revocation, accounting,
cache deletion and whether the sender can tell which items a recipient looked at.
Refusal, absence or incompatibility leaves the normal offer and save decision intact.
Neither a preview request nor a button click accepts an offer or grants folder access.

Before shipping any option, review disclosure and accessibility, exercise the actual CLI,
update the specification, schema, generated fixtures, Rust and Python together and add
negotiated, omitted, malformed, timeout and refusal cases to the kit. Keep the ordinary
file-only exchange working with an old peer in both directions.
