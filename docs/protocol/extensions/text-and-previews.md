# Text actions, thumbnails and push previews

Three decisions for [#171](https://github.com/Today20092/peerdrop/issues/171). All three stay
off. The following experiments run against generated data only. They do not register fields,
change the CLI or add decoders. The [extension process](../../extensions.md) still applies.

## 1. Try a hint for a saved file

The current [offer](../peerdrop-v2.md#61-offer) sends text as a UTF-8 file. Keep that
interoperability. The [LocalSend preparation metadata](https://github.com/localsend/protocol/blob/main/README.md#41-preparation-metadata-only)
and [Magic Wormhole text transfer](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/main/file-transfer-protocol.md)
suggest useful shortcuts. Here the offer must never contain the message itself.

**Draft.** A sender may attach `x-text-intent` to a file only when its user explicitly chooses
an intent and both hellos list the capability of that name. Recompute on every attempt.
Omit it when unsupported, on an unknown size, or when the bytes fail the checks below.
Keep the same file, name, digest and ordinary save prompt. A MIME type or file extension
alone never enables an action.

| Value | Button offered after a verified save | What the click authorizes |
| --- | --- | --- |
| `text` | Show text | Display plain text in a non-executing view |
| `clipboard` | Copy | Copy those exact characters once |
| `url` | Open link | Show the full destination and require confirmation before leaving the app |

Apply [§3.2](../peerdrop-v2.md#32-json-rules) and [§4.4](../peerdrop-v2.md#44-fail-closed-and-experiments).
An old decoder ignores the field. A decoder that understands it rejects a non-null hint
without negotiation, a non-file, a duplicate or a malformed code. An unknown well-formed
code is inert. Null means absent. Never carry a button between retries, overwrite choices
or items. The [snapshot](../peerdrop-v2.md#65-paged-manifests) does not establish an intent.

* Only exact `text/plain`, known size 1–65,536 **bytes**, strictly valid UTF-8 without NUL.
  Check the verified bytes, never the sender's filename or a new file at the old path.
  Ordinary transfer length and integrity errors still fail the transfer. If hint checks fail
  on a saved file, just show the file. Display control characters visibly in confirmation UI.
* For this small experiment only, a URL fits 2,048 bytes and starts with `https://`.
  Require at least two lower-case ASCII labels of up to 63 characters. Start each with
  a letter, allow only letters and digits and end with a 2–63 letter suffix.
  An optional slash starts a path of ASCII letters, digits, slashes, underscores and hyphens.
  Skip credentials, ports, queries, whitespace, escapes, embedded controls and other schemes.
  This conservative subset makes no assertion about the destination's safety. Do no lookup,
  link expansion, markup rendering, execution or automatic clipboard update.
* A future CLI could take the intent separately from a **file path**. Keep `--text` as it
  works today. Never echo a body, destination URL or clipboard content to JSON or a log.
  A headless receiver saves under ordinary policy. An agent has no standing click permission.

### Offline proof

The [Python prototype](../../../interop/python/tests/test_text_intent.py) encodes synthetic
offers and passes them through the unextended v2 decoder. It generates the decision corpus
in memory. A [JavaScript model](../../../interop/studies/intent.mjs) checks the same decisions
with a different URL parser. `allow-*` means an explicit matching gesture was modeled.
Neither program opens anything. These are two models by one author, not independent peer
implementations or a promoted kit extension.

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_text_intent.py interop/python/tests/test_v2_preview.py -W error
PYTHONPATH=interop/python uv run --frozen --project interop/python python interop/python/tests/test_text_intent.py | node interop/studies/intent.mjs
uv run --frozen --project interop/python python interop/python/kit.py --role full-peer --jobs 1 --only 'experiment.preview.*' -- python interop/python/adapters/python_peer.py
uv run --frozen --project interop/python python interop/python/kit.py --role full-peer --jobs 1 --only 'experiment.preview.*' -- python interop/python/adapters/peerdrop_cli.py "$CLI" "$VECTORS"
```

All 12 capability combinations and 31 decisions passed, including malformed hints, non-UTF-8,
size boundaries, wrong gestures and a missing save. Both adapters passed all 39 picture
checks on contract `bf3eaaf441d26b04`. Each report covers only that subset. For Rust,
set `CLI` to the command and `VECTORS` to its [vector helper](../../../crates/peerdrop-cli/examples/kit_vectors.rs).
The helper handles the picture checks. The command supplies its version. This run used
the [PeerDrop 0.1.0 Linux CLI](../routerless-handoff.md#what-the-lab-proved) and a local helper
with SHA-256 `e4ae5411500563dc04f571b97fd8e10268e451f2c84c38fd198f2c88002aabd6`.
The helper's source revision is unknown. Repeat with a pinned helper before release.

The Python session tests cover a token refusal, an unnegotiated fetch, successful
selection, an interrupted answer and a push requesting a preview. [#199](https://github.com/Today20092/peerdrop/pull/199)
separately exercises timeout and cancellation during a slow read.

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
proposed intent. For each file and direction, approval requires the exact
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
