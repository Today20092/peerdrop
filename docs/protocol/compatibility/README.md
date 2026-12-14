# Compatibility reports

These reports show what three version 2 peers of this repository do when the [verification kit](../conformance.md#check-a-version-2-peer) tests them. Version 2 is a [draft](../../versioning.md#the-protocol), so a report is true for one contract and one commit only.

| Report | Peer |
| --- | --- |
| `peerdrop-cli` | The [`peerdrop` command](../../../crates/peerdrop-cli/README.md), which runs the Rust library |
| `peerdrop-py` | The [Python peer](../../../interop/python/README.md), written from the specification |
| `clean-room-sender`, `clean-room-receiver` | The [client that a fresh agent built](../../../interop/clean-room/README.md) from the documents. It claims the two smallest roles, so it has two reports. Nobody maintains it |

We made these reports ourselves, with our own kit. No outside party has checked them. The kit runs over loopback on one computer, so a report says nothing about real networks or other systems.

## How to read a result

| Word | Meaning |
| --- | --- |
| `pass` | Every rule that binds the peer was shown to hold, but for the rules that only a person can check |
| `fail` | At least one check failed |
| `incomplete` | Nothing failed, but the kit could not see whether some rule that binds the peer holds. It is not a pass |
| `unsupported` | The peer does not have the feature, or the program that drives it has no way to show it. The check proves nothing |
| by hand | Only a person can check it |

Checks are single tests. Rules are the [rules of the protocol by role](../conformance/rules-v2.md), and one rule may need many checks.

## Make them again

You need [uv](https://docs.astral.sh/uv/), [Rust](https://rustup.rs) and a C compiler. From a clean checkout, run:

```sh
uv run --frozen --project interop/python python interop/python/compatibility.py
git diff docs/protocol/compatibility
```

It takes about five minutes after the build. The new reports replace the old ones, so `git diff` shows every difference. Only these fields may differ:

- `peer.commit`: the commit that you have checked out
- `environment`: the system and the time
- `tools.python`: the version of Python
- the line below "Results" on this page, which repeats some of them

Any other difference is a change in a peer, the kit or the contract, or a check that depends on time. On a busy computer, run the command again before you report it. Say so if the two runs differ.

Each JSON file has the [format of the kit's report](../schema/conformance-report-v1.schema.json). Two things are different from what the kit prints. The time of each check is left out. A failed check does not repeat what the peer said, because that text can hold paths or ids, and `next_command` shows it to you.

<!-- The rest is made by interop/python/compatibility.py. -->
