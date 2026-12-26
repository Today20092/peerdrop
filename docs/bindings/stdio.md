# A child process for one local transfer

This executable example uses the draft [application contract](application.md). The
[host](../../interop/python/sidecar_host.py) starts a [child](../../interop/python/sidecar.py)
with private standard streams. The child generates 4 KiB, starts the Rust CLI as sender
and a Python receiver on this computer, and removes its temporary homes and output on exit.
It cannot take a caller's file, choose an external destination or offer a network control port.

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

## Transcript

Each line below has a direction for the reader. On the pipe send only the JSON object and LF.
The prompt is a placeholder. Reply with the exact handle from the current offer.

```text
host   {"op":"hello","v":1}
child  {"event":"ready","v":1,"app":"peerdrop-app/1","operations":["send_sample","consent","cancel","shutdown"],"max_frame":1024,"max_pending":1}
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

## Limits and trust

- Use UTF-8 JSON Lines. Limit each frame to 1,024 bytes including LF. One child handles one
  request, one question and one terminal event. A job ID is `j` followed by one to six digits
  without leading zeros. The other names are handles local to this process. They expire on exit.
- Read at most one command ahead. This sample emits no progress queue. Its entire successful
  transcript fits in one frame's worth of bytes. A larger host must coalesce progress as in the
  [application contract](application.md#lifetime-and-order) and keep decisions and terminal events.
- Reject unsupported versions before starting a transfer. Unknown fields, duplicate keys, invalid
  frames and stale decisions cause exit 2. Only a fixed diagnostic may go to stderr. Never treat
  stderr as control input. A second response cannot reverse a completed delivery.
- Closing input before consent cancels the attempt. After consent the child drains a bounded
  transfer. The sample allows 45 seconds for the transfer and 60 seconds in the host.
  A missing terminal result leaves delivery unknown. Do not assume a retry is safe.
- Both processes and the selected CLI run as the same user. Only run trusted programs.
  The child inherits the user's access. There is no sandbox or service. File bytes stay on
  the transfer connection. This example has no persistent records after cleanup. Use the
  [CLI restart checks](application.md#reproduce-the-host-decisions) for durable recovery.

The broader [sidecar proposal](https://github.com/Today20092/peerdrop/issues/185) still needs
real sources and destinations, additional operations and restart reconciliation. Any service
or new access mechanism needs its own review.
