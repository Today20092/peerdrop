# A private child process for one job

This executable example uses the draft [application contract](application.md). The
[host](../../interop/python/sidecar_host.py) starts a [child](../../interop/python/sidecar.py)
with private standard streams. The original `send_sample` generates 4 KiB and removes its
temporary homes and output on exit. For caller-selected files the [job handler](../../interop/python/sidecar_cli.py)
uses the installed CLI and the Python peer. It opens no network control port.

## Try all three decisions

Build the CLI from this checkout. To use a different build, set `PEERDROP_CLI` to its executable.
The host prints only the outcome. The commands below should produce `saved`, `declined` and
`cancelled`, in order.

```sh
cargo build --locked -p peerdrop-cli
uv run --frozen --project interop/python python interop/python/sidecar_host.py accept
uv run --frozen --project interop/python python interop/python/sidecar_host.py decline
uv run --frozen --project interop/python python interop/python/sidecar_host.py cancel
uv run --frozen --project interop/python pytest -q interop/python/tests/test_sidecar.py
```

## Sample transcript

Each line below has a direction for the reader. On the pipe send only the JSON object and LF.
The prompt is a placeholder. Reply with the exact handle from the current offer.

```text
host   {"op":"hello","v":1}
child  {"event":"ready","v":1,"app":"peerdrop-app/1","operations":["send_sample","consent","cancel","shutdown","discover","probe","send","fetch","receive","check","retry","pause"],"max_frame":1024,"max_pending":1}
host   {"op":"send_sample","job":"j1"}
child  {"event":"started","job":"j1","attempt":1,"peer":"peer-a","delivery":"d1"}
child  {"event":"offered","job":"j1","prompt":"<prompt>","items":["a"],"bytes":4096}
host   {"op":"consent","job":"j1","prompt":"<prompt>","accept":true}
child  {"event":"accepted","job":"j1","prompt":"<prompt>","selected":["a"]}
child  {"event":"committed","job":"j1","item":"a"}
child  {"event":"ended","job":"j1","outcome":"saved"}
host   {"op":"shutdown"}
child  {"event":"stopped"}
```

A refusal uses `"accept":false`. Expect `ended` with `declined`, `user_declined` and the
same prompt. To cancel during consent send `{"op":"cancel","job":"j1"}`. The child
acknowledges the request and ends the attempt as `cancelled`. After a decision, it drains the
transfer and preserves its actual outcome. A save requires both a receipt and matching bytes.

## Caller-selected jobs

The same handshake starts each job. Use a trusted `PEERDROP_CLI` and set `PEERDROP_HOME`
to an absolute, private directory dedicated to one outgoing delivery. Keep it across restarts.
The host must serialize work in that home and retain the intended peer, inputs, destination,
ID and attempt number. A delivery ID starts with a lowercase ASCII letter and has at most
47 more lowercase letters, digits or hyphens. Every path is absolute. Give `link` the name
of a protected invitation file. Never send its contents or pass a secret as an argument.

In Python, call `await sidecar_host.run(env, "send", delivery="report", source=source, link=invitation)`
with a complete child environment and path strings. The return value is a private list of
events. Read the last outcome. Keep the list out of logs. The [executable examples](../../interop/python/tests/test_sidecar.py)
include both ends of a send, a subset selection, a fetch, a pause and restart recovery.

| Operation | Additional request fields | Effect |
| --- | --- | --- |
| `discover` | None | Run CLI nearby discovery for one second. Emit up to 32 `peer` events with endpoint ID and protocol, then `discovered` with the count omitted in `more`. This uses LAN multicast and can probe nearby peers. |
| `probe` | `peer`, `port` | Use the Python v2 probe with a fresh identity and a 127.0.0.1 hint. Return `profile` with untrusted `claims`, or `refused`. No offer or pairing. |
| `send` | `delivery`, `source`, `link` | Send one file with v2 and one CLI attempt. |
| `fetch` | `delivery`, `into`, `link` | Fetch an existing share with one attempt. Never request replacement. |
| `receive` | `into`, `advertise:true` | Explicitly advertise an inbox on the local network with a fresh temporary identity. Wait for one offer. |
| `check` | `delivery` | Inspect the matching local CLI record and check delivery without sending payload. |
| `retry` | `delivery`, `attempt` (2 to 999999) | Check first. Only an eligible result permits one retry in that same home. |

The CLI runs with argument arrays. The child checks the full `describe` response before
real work. CLI transfers use `--local`, which disables relays and public lookup but **can
use public or VPN addresses in a link**. The loopback hint in a probe does not restrict
subsequent transport paths. Choose trusted invitations. The Python peer cannot enforce
`local_only`. There is no route override, experiment, pairing, token creation or copy approval.

For `receive`, the host's async `observe` callback gets the listening peer and port.
The sender needs a matching invitation. The async `decide` callback receives the inspected
offer with the sender's peer ID, names and total bytes. Return a nonempty list of exact
names to accept or `None` to decline. Without a callback the host declines. Treat names
as untrusted display text. Only one to five distinct named entries fitting 640 bytes as
a JSON list are supported. There is no automatic approval of unknown items.

```text
host   {"op":"receive","job":"j2","into":"/tmp/inbox","advertise":true}
child  {"event":"started","job":"j2","attempt":1}
child  {"event":"listening","job":"j2","peer":"<receiver>","port":43123}
child  {"event":"offered","job":"j2","prompt":"<prompt>","peer":"<sender>","items":["keep","skip"],"bytes":2048}
host   {"op":"consent","job":"j2","prompt":"<prompt>","accept":true,"selected":["keep"]}
child  {"event":"accepted","job":"j2","prompt":"<prompt>","selected":["keep"]}
child  {"event":"committed","job":"j2","item":"keep"}
child  {"event":"ended","job":"j2","outcome":"partial","reason":"items_failed","state":"partial","counts":{"saved":1,"skipped":1},"not_arrived":{"skip":"skipped"}}
```

Omitting `selected` with `accept:true` approves all inspected names. A decline needs only
`accept:false` and the matching prompt and job. The child translates the prompt into the
current CLI question. A new receiver has no saved grants, pairing or earlier receipts.
Use a long-lived CLI receiver when senders must reconcile after the receiver exits.

## How a job ends

Each job has one `ended` event. Its `outcome` is one of these. An outcome that is not in this
table means stop and keep the record.

| `outcome` | What is true | What the host does |
| --- | --- | --- |
| `saved` | The receiver confirmed that every item is stored. | Stop. |
| `received` | A receiver that cannot store files, such as a browser, took every item. | Stop. |
| `arrived` | A check found the delivery complete. It has no new item receipts. | Stop. |
| `partial` | Some items arrived. `counts` and `not_arrived` say which. | Show it. Check the same ID. |
| `declined` | A person refused. | Stop. Never send it again unasked. |
| `cancelled` | The job stopped on request, or the host closed the input. | Stop. |
| `paused` | The job stopped on request and can go on. | Check, then retry. |
| `failed` | The job did not finish. | Resolve `reason`, then check. |
| `unconfirmed` | The receiver may have the files. | Check. Never send a second copy. |
| `discovered` | Discovery ended. `more` counts the peers it left out. | Read the `peer` events. |
| `profile` | The probed peer answered with `claims`. | Treat them as untrusted. |
| `refused` | The probed peer gave no profile. | Stop. |

`reason` is present when there is one. The child itself uses the words below. Any other word is
the CLI's own and keeps its meaning from the [command guide](../commands.md).

| `reason` | Comes with | Meaning |
| --- | --- | --- |
| `user_declined` | `declined` | A person refused. |
| `no_answer` | `failed` | Nobody answered the offer in time. |
| `invalid_request` | `failed` | A frame broke the rules. The child exits with 2. |
| `id_in_use` | `failed` | This home already holds a delivery. |
| `not_found` | `failed` | This home does not hold that delivery. |
| `peer_error` | `failed`, `unconfirmed` | The CLI or the peer broke off. |
| `unconfirmed` | `unconfirmed` | The sample ended without a receipt. |
| `frame_too_large` | `unconfirmed` | The result did not fit in one frame. Check the ID. |
| `unsupported_version` | An `error` event before any job | The host asked for another version. |

## Stops and recovery

For interactive control use `child`, `begin`, `stop`, `event` and `shutdown` as in
`test_reconnect`. Wait for `running` on a send, fetch or retry, then send one
`{"op":"pause","job":"j3"}` or `{"op":"cancel","job":"j3"}`. The child requests a
whole-transfer stop from the CLI. Only `ended` settles the attempt. A receipt may win
the race. Cancel can also close a waiting receiver before consent. After consent the
receiver drains the operation. This interface has no per-item stop.

If the host dies, restart with the same home and ID. For example, a previously confirmed
delivery can return the stored state with no new item receipt.

```text
host   {"op":"check","job":"j4","delivery":"report"}
child  {"event":"started","job":"j4","attempt":1,"delivery":"report"}
child  {"event":"ended","job":"j4","exit":0,"state":"arrived","outcome":"arrived"}
host   {"op":"shutdown"}
child  {"event":"stopped"}
```

Stop at `arrived`, `saved` or `received`. Only `saved` reports durable saves. A browser
handoff can only say `received`. Preserve `partial` counts and review skipped items.
Only an explicit `user_declined` counts as a person's refusal. An unanswered prompt
ends with `failed` and `no_answer`. A matching answer crossing this timeout has no effect.
Never restart a decline or cancellation. For `failed`, `paused` or `unconfirmed`, check
the same ID. Where available the final frame includes CLI `exit`, `reason`, `state`
and `recovery`. Stop on unfamiliar results. After resolving the cause, the host may
explicitly request `{"op":"retry","job":"j5","delivery":"report","attempt":2}`.
The child verifies the recorded outcome and fresh check again. It requires an explicit
`retry` from that check. A skipped item, missing advice or `confirm_copy` stops the
retry. A repeated send or fetch in an occupied home fails with `id_in_use`.

## Limits and trust

- Use UTF-8 JSON Lines. Limit each frame to 1,024 bytes including LF. One child handles one
  request, one question and one terminal event. A job ID is `j` followed by one to six digits
  without leading zeros. Correlate by job and event order. Only the CLI delivery ID and
  persistent peer identities survive restart. Prompts expire with the attempt.
- Read at most one command ahead. The host retains at most 64 events. Synchronous writes
  apply backpressure. No progress is buffered or emitted. A future progress producer must
  replace stale counters per item and preserve decisions and terminal events.
- Reject unsupported versions before starting a transfer. Unknown fields, duplicate keys, invalid
  frames and stale decisions cause exit 2. Only a fixed diagnostic may go to stderr. Never treat
  stderr as control input. A second response cannot reverse a completed delivery.
- Close input or send `shutdown` to stop waiting. An interrupted sender may have committed
  remotely. Reconcile even if no terminal result arrived. The child allows 45 seconds for
  work and the host allows 60 seconds. A hard kill of the child can leave a CLI process that
  finishes the transfer, or stops at its own 40-second timeout. Until then `check` says `state`
  `running` and never `retry`. Wait and check again.
- Both processes and the selected CLI run as the same user. Only run trusted programs.
  The child inherits the user's access. There is no sandbox or service. File bytes stay on
  the transfer connection. Private events may identify peers and files. Never log them.
  This is a draft for [#185](https://github.com/Today20092/peerdrop/issues/185).
  Any service or new access mechanism needs its own review.
