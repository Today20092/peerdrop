# The command tells an agent everything in fields of its one reply

Accepted 2026-12-26.

An agent that runs `peerdrop` branches on fields, starts the next command from them, and loses what scrolls out of its context. So each fact it needs is a field of the JSON reply on stdout, a failure too, and the output only grows.

## Consequences

- `next` stays text for a person. `next_steps` holds the same commands as `args`, to start without a shell. A step that needs a value or a person's yes is not `ready`, and `needs` says what is missing.
- A command that did its work, but not quite as asked, says so in `warnings`, each with a `reason` of its own. The exit code stays 0.
- A list that was cut sets `truncated` and counts the rest in `dropped`.
- `untrusted` names the fields whose text another peer wrote. The text itself stays as it is, with characters that could disguise it as JSON escapes.
- A wrong name or id gets `closest`, and nothing is done with the guess.
- `peerdrop describe` declares every field, and what each command changes and how to take that back. A test compares each reply of the test suite with it, and `crates/peerdrop-cli/tests/interface.json` records every name.

## Considered options

- Failures on stderr: rejected, because programs read them from stdout today, and [the contract](../versioning.md#the-command-and-its-json) covers them.
- Arguments in place of the text in `next`: rejected, because the type of a field does not change.
- `next_steps` in each row of `list`: rejected, because `id` and `recovery` say the same in fewer bytes.
