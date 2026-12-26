# One transfer from a host application

[peerdrop-app/1](application-v1.json) is a draft for wrappers. Its [examples](send-traces.json)
describe normalized host events for one selected item. They are synthetic. The existing
[CLI](../commands.md) still returns its own JSON. There is no sidecar or published binding here.

## Run a real host

```sh
peerdrop describe
peerdrop describe send
uv run --frozen --project interop/python python interop/python/pair_matrix.py --peer target/debug/peerdrop
```

Build the executable as in the [pair guide](../protocol/compatibility/pairs.md). The executable
[Python host](../../interop/python/pair_matrix.py) uses temporary homes. In `to_rust` the host
starts `serve`, selects the endpoint in the invitation, starts a push and checks the prompt
against its own peer and generated file. In `to_python` it reverses roles. Look for both
`bytes_match` and `saved_receipt`. Use the [selection example](../commands.md#accept-only-the-files-you-need)
for a real person's decision. To refuse, use `peerdrop decline -- QUESTION` instead of approving.
[Recovery](../commands.md#give-it-to-an-ai-agent) shows how a host checks or retries a failed send.

Read `v`, commands, streams, exit codes, reasons and recovery actions from the **full** description.
Use the filtered description for arguments only. Select a supported app major and CLI version
before starting work. Ignore extra fields. Preserve unknown values in typed results and stop
automatic action on unknown states. Removing a field or changing its meaning requires a new
major. Probe and explicit shutdown are proposed host methods. Today stop only the process the
host started. Sender `--progress` is for stderr. Never parse it as a stream of CLI JSON events.

## Lifetime and order

- The **job** belongs to the host. Persist the intended peer, source, destination, options and
  **delivery** ID before starting. The **attempt** changes on retry. The authenticated **peer**
  ID identifies the endpoint. A display name cannot select it. An **item** belongs to one
  delivery. The CLI may select by exact path. A **prompt** ID answers just one pending question
  in that home. Expire it after a decision, disconnect or restart. Never substitute a delivery ID.
- Start once. An offer can lead to decline or one explicit selection from the inspected items.
  A valid separate grant can supply consent. Progress may repeat. A cancellation request has
  no terminal meaning. Preserve a confirmed commit if cancel races it. Keep each item's result
  in a partial transfer. A download handed to the browser can only say `received`.
- End exactly once per attempt. A lost acknowledgement leaves the sender uncertain even if the
  receiver saved the file. Reopen the same home, reconcile with `list` and `check` using the same
  ID. Never infer a retry from a timeout or decline. Only follow explicit `retry` after its cause
  clears. A possible duplicate always needs a person's approval. Issue a fresh attempt and
  reconcile the previous result before repeating any request.
- The catalog gives proposed host defaults. Cap each job at 64 queued events, replace stale
  progress for the same item, and apply backpressure before losing a decision or terminal event.
  Drain both process pipes. Respect [protocol deadlines](../protocol/peerdrop-v2.md#34-deadlines)
  and the caller's earlier deadline. Release handles after the terminal result and drain.
  A disconnected host cannot infer that the remote operation stopped.
- Require negotiated features for remote actions. A local pause or cancellation may still
  stop local work. Never discard required token proof, destination, route policy or consent.
  Use argument arrays and protected link files. Retain only allowlisted status codes and
  counters in diagnostics. Never execute `next`, or log private IDs, paths, links or peer text.
