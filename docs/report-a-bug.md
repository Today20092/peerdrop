# Report a bug

Send us what `peerdrop doctor` prints and, for a failed transfer, a trace. Both leave out your names, files and addresses.

**A security problem does not go in an issue.** [Report it in private](../SECURITY.md).

## What to do

1. Run `peerdrop doctor`. It may name the problem and the command that helps.
2. If a transfer fails, run it again with a trace. The file must not exist yet:

   ```sh
   peerdrop send ./backup.tar --to inbox.secret --trace-out trace.jsonl
   ```

   `fetch`, `retry` and `serve` have `--trace-out` too. A trace from each side helps most.
3. Read both outputs before you send them. They are short.
4. [Open an issue](https://github.com/Today20092/peerdrop/issues/new?template=bug.yml). Say what you did, what you expected and what happened. Give the version that `peerdrop --version` prints. If you built it yourself, give the commit too, because the version does not show it.

## What they hold

| | `peerdrop doctor` | `--trace-out` |
| --- | --- | --- |
| Program | Version, system, type of processor | The same |
| Network | The route policy, how many relays and addresses of each kind, and whether a relay answers. Lifetime counts of direct, relayed and failed connections | The policy, whether the path is local, public or over a relay, its round trip, and how many packets were sent and lost |
| Transfers | The last 20: result, number of items, total bytes and how many minutes ago | One line for each event, with its time from the start, bytes and result |
| This computer | How many tokens, paired devices and waiting offers there are, and whether other users can read the secrets | Nothing |

Peers and transfers are numbered: 1, 2, 3.

**Left out:** names of files, folders, people and devices, addresses and names of servers, peer ids and transfer ids, links, tokens, spoken codes, and the text of errors. Each value is a number, a yes or no, or a word that is written in the program itself. So an unknown reason appears as `other`. [`trace.rs`](../crates/peerdrop-cli/src/trace.rs) has the whole list.

The sizes and times are real. If the size of a file is a secret, do not send them.

## What not to send

- **The normal output of other commands.** It names your files and devices.
- **Link files, or anything from `~/.peerdrop`.** They work like passwords. If you posted a link by mistake, run `peerdrop token list`, then `peerdrop token revoke ID`.

## A bug in your own implementation, or in the protocol

Run the [verification kit](protocol/conformance.md#check-a-version-2-peer). Send the failed check with its `test_id`, `spec_section`, `expected` and `actual`. A kit report can hold paths of your computer, in `adapter`, `next_command` and `peer_log`. Remove them first.
