# One transfer from a host application

[peerdrop-app/1](application-v1.json) is a draft for wrappers. Its [examples](send-traces.json)
describe normalized host events for one selected item. They are synthetic. The existing
[CLI](../commands.md) still returns its own JSON. Try the [local child process](stdio.md) with generated data. A production sidecar and published bindings remain planned.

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

To send one file with the installed command or the Rust library, follow
[First verified transfer](../protocol/minimal-v2.md).

## Negotiate the host interface

Read `v`, commands, streams, exit codes, reasons and recovery actions from the **full** description.
Use the filtered description for arguments only. Select a supported app major and CLI version
before starting work. See the
[per-major support rules](../protocol/compatibility/local-programs.md#support-rules-for-the-draft)
for the oldest-supported, previous and current local program window, newer-app
downgrades and refusing an incompatible major before any data moves. Ignore extra fields. Preserve unknown values in typed results and stop
automatic action on unknown states. Removing a field or changing its meaning requires a new
major. Probe and explicit shutdown are proposed host methods. Today stop only the process the
host started. Sender `--progress` is for stderr. Never parse it as a stream of CLI JSON events.

The host error combines the process exit status with the JSON `reason`, `recovery` and
delivery `id` when present. Preserve unfamiliar codes. The catalog's `stop` means return
control to the person. `check_first` chooses the read-only delivery check before any new
attempt, even if the CLI offers `retry`. `follow_recovery` permits only a known action
for that same delivery. No recovery hint means stop. `confirm_copy` always needs a human.
A proposed probe would return a profile or refusal without opening a transfer. A proposed
shutdown would stop new requests and drain only work this host owns.

## Reproduce the host decisions

Build the CLI first. Run the [host checks](../../interop/python/tests/test_app_contract.py)
with the same binary used for the [pair run](../protocol/compatibility/pairs.md).

```sh
cargo build --locked -p peerdrop-cli
uv run --frozen --project interop/python pytest -q interop/python/tests/test_app_contract.py
```

The tests use the default debug binary or `PEERDROP_CLI`. Without a binary only the
fixture checks run. Both receiver implementations decline the same generated offer with
`user_declined`. The Python host also cancels an unanswered offer and requests cancellation
after the receiver's commit. It drops a final receipt in one test and kills its own sending
child in another. Each time a new process checks the same delivery, sees one saved file and
handles a repeated request without a second prompt or copy. These are local CLI tests.
The normalized events belong to the host. A child that died did not emit a terminal reply.

## Lifetime and order

- The **job** belongs to the host. Persist the intended peer, source, destination, options and
  **delivery** ID before starting. The **attempt** changes on retry. The authenticated **peer**
  ID identifies the endpoint. A display name cannot select it. An **item** belongs to one
  delivery. The CLI may select by exact path. A **prompt** ID answers just one pending question
  in that home. Expire it after a decision, disconnect or restart. Never substitute a delivery ID.
- Start once. An offer can lead to decline or one explicit selection from the inspected items.
  A valid separate grant can supply consent. A
  [receive grant](../protocol/extensions/receive-grants.md) does so without a prompt: the event is
  `accepted_by_grant`, in place of `offered` and `accepted`. Progress may repeat. A cancellation request has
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
