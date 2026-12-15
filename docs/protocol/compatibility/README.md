# Compatibility reports

These reports show what three version 2 peers of this repository do when the [verification kit](../conformance.md#check-a-version-2-peer) tests them. Version 2 is a [draft](../../versioning.md#the-protocol), so a report is true for one contract and one commit only.

| Report | Peer |
| --- | --- |
| `peerdrop-cli` | The [`peerdrop` command](../../../crates/peerdrop-cli/README.md), which runs the Rust library |
| `peerdrop-py` | The [Python peer](../../../interop/python/README.md), written from the specification |
| `clean-room-sender`, `clean-room-receiver` | The [client that a fresh agent built](../../../interop/clean-room/README.md) from the documents. It claims the two smallest roles, so it has two reports. Nobody maintains it |

The [web page](../../../interop/web/README.md) has no report here. It needs a browser and a build for the web, which the one command below does not set up.

We made these reports ourselves, with our own kit. No outside party has checked them. The kit runs over loopback on one computer, so a report says nothing about real networks or other systems.

## How to read a result

**Local-only networking during network changes remains unverified on Linux and macOS.**
Linux checks new sockets periodically. macOS has no equivalent interface pinning in this build.
Do not rely on either implementation for strict interface confinement during a network change.
Before claiming support, capture traffic on both interfaces while a transfer switches networks,
including newly opened sockets, and verify that no packet leaves on a disallowed interface.
Record the OS build, interfaces, policy, transfer result and capture summary for each run.

| Word | Meaning |
| --- | --- |
| `pass` | Every rule that binds the peer was shown to hold, but for the rules that only a person can check |
| `fail` | At least one check failed |
| `incomplete` | Nothing failed, but the kit could not see whether some rule that binds the peer holds. It is not a pass |
| `unsupported` | The peer does not have the feature, or the program that drives it has no way to show it. The check proves nothing |
| by hand | Only a person can check it |

**CLI evidence.** The CLI adapter uses the command for transfers. The report generator also builds a separate Rust example for public test vectors (§12). It calls the same library as the command. When the adapter runs without that example, vector checks are unsupported. Older reports identify only the command in the adapter arguments.

Checks are single tests. Rules are the [rules of the protocol by role](../conformance/rules-v2.md), and one rule may need many checks.

## Make them again

You need [uv](https://docs.astral.sh/uv/), [Rust](https://rustup.rs) and a C compiler. From a clean checkout, run:

```sh
uv run --frozen --project interop/python python interop/python/compatibility.py
git diff docs/protocol/compatibility
```

It takes about eight minutes after the build. The new reports replace the old ones, so `git diff` shows every difference. Only these fields may differ:

- `peer.commit`: the commit that you have checked out
- `environment`: the system and the time
- `tools.python`: the version of Python
- the line below "Results" on this page, which repeats some of them

Any other difference is a change in a peer, the kit or the contract, or a check that depends on time. On a busy computer, run the command again before you report it. Say so if the two runs differ.

**Known:** `scenario.a_receiver_that_stays_on_the_local_network` failed once for the Python peer on 2026-12-14, before these reports. The kit ran 8 checks at once then, on a computer that was also busy. The check passed alone, and the published run has it as passed. The cause is not found yet.

Each JSON file has the [format of the kit's report](../schema/conformance-report-v1.schema.json). Two things are different from what the kit prints. The time of each check is left out. A failed check does not repeat what the peer said, because that text can hold paths or ids, and `next_command` shows it to you.

<!-- The rest is made by interop/python/compatibility.py. -->

## Results

Kit 1.0.0, rules 2.0-draft.1, contract `9a8325318ef2`. Commit `228cc7566c6d`, Windows 11, 2026-12-14.

| Report | Role | Verdict | Checks: pass | fail | unsupported | Rules: pass | fail | unsupported | by hand only |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| [peerdrop-cli](peerdrop-cli.json) | `agent-cli` | **incomplete** | 603 | 0 | 122 | 76 | 0 | 15 | 10 |
| [peerdrop-py](peerdrop-py.json) | `full-peer` | **incomplete** | 722 | 0 | 3 | 90 | 0 | 1 | 10 |
| [clean-room-sender](clean-room-sender.json) | `minimal-sender` | **pass** | 257 | 0 | 78 | 40 | 0 | 12 | 5 |
| [clean-room-receiver](clean-room-receiver.json) | `minimal-receiver` | **pass** | 362 | 0 | 129 | 56 | 0 | 17 | 9 |

### What peerdrop-cli did not show

| Rule | What it says | Level | Result | Checks passed | Why |
| --- | --- | --- | --- | --- | --- |
| `hello.meeting` | In a meeting by code the initiator leaves its labels out too | optional | **unsupported** | 0 of 1 | `peerdrop send` has no meeting by code, so it always names itself |
| `hello.labels_shown` | Labels are shown apart from the identity, cut, and without control characters | optional | **unsupported** | 0 of 5 | the `peerdrop` command does not show how it computes a `labels` |
| `route.pairs` | A session allows what both policies allow, for all 16 pairs | mandatory | **unsupported** | 0 of 16 | the `peerdrop` command does not show how it computes a `route` |
| `answer.some_items` | The person can take some items and leave others | optional | **unsupported** | 0 of 1 | `peerdrop approve` takes an offer as a whole |
| `manifest.digest` | snapshot_blake3 is the digest of the items in canonical order | optional, announced | **unsupported** | 0 of 2 | the `peerdrop` command does not show how it computes a `snapshot` |
| `pause.items` | pause stops items and keeps what arrived. cancel can name items | optional, announced | **unsupported** | 26 of 27 | `peerdrop send` gives a digest only to a file that it sent before |
| `ranges.bao` | Ranges of a file are checked against its digest before a byte is written | optional, announced | **unsupported** | 3 of 16 | `peerdrop send` gives a digest only to a file that it sent before |
| `ranges.payload` | A range has the pre-order encoding with 16 KiB chunk groups, and ends where the range ends | optional, announced | **unsupported** | 9 of 11 | `peerdrop send` gives a digest only to a file that it sent before |
| `identity.fingerprint` | A fingerprint that is shown is the one this document computes | mandatory | **unsupported** | 0 of 5 | the `peerdrop` command does not show how it computes a `fingerprint` |
| `token.form` | A token is read exactly, and token_id comes from its secret | mandatory | **unsupported** | 0 of 9 | the `peerdrop` command does not show how it computes a `token` |
| `token.proof` | Each operation has a fresh proof, bound to the session, both peers, the stream and the transfer | mandatory | **unsupported** | 8 of 14 | the `peerdrop` command does not show how it computes a `proof` |
| `recovery.forgotten` | A kept part is not used once its delivery is forgotten | optional | **unsupported** | 0 of 1 | the `peerdrop` command forgets a delivery only with time |
| `delivery.check` | delivery_check is answered with the stored results, only for the peer that sent them | mandatory | **unsupported** | 5 of 6 | the `peerdrop` command forgets a delivery only with time |
| `link.read` | A link is read exactly, and a broken one is refused | mandatory | **unsupported** | 0 of 56 | the `peerdrop` command does not show how it computes a `link` |
| `link.policy` | Only the hints that the route policy allows are used | mandatory | **unsupported** | 0 of 4 | the `peerdrop` command does not show how it computes a `link_hints` |

### What peerdrop-py did not show

| Rule | What it says | Level | Result | Checks passed | Why |
| --- | --- | --- | --- | --- | --- |
| `token.limits` | Expiry, revoking, the bound peer, uses and bytes hold, also after a crash | mandatory | **unsupported** | 17 of 20 | peerdrop_py limits a token only by its uses and its time |

### What clean-room-sender did not show

It has no support for these optional capabilities, so their rules were not checked:

- `multi_transfer`: `session.persistent`
- `paged_manifest`: `manifest.digest`, `manifest.pages`
- `pause`: `pause.items`
- `fetch`: `fetch.asks`, `fetch.fail_closed`, `fetch.delivery`
- `bao_ranges`: `ranges.bao`, `ranges.payload`
- `token`: `token.form`, `token.proof`, `token.storage`

### What clean-room-receiver did not show

It has no support for these optional capabilities, so their rules were not checked:

- `multi_transfer`: `session.unique_transfers`, `session.persistent`
- `paged_manifest`: `manifest.digest`, `manifest.pages`
- `pause`: `pause.items`
- `fetch`: `fetch.asks`, `fetch.fail_closed`, `fetch.delivery`
- `bao_ranges`: `ranges.bao`, `ranges.payload`
- `token`: `token.form`, `token.proof`, `token.limits`, `token.storage`
- `delivery`: `recovery.remembers`, `delivery.one_at_a_time`, `delivery.check`

### What only a person can check

The kit cannot check these rules, or only a part of them. **No report here says that a person did.**

| Rule | How to check it | peerdrop-cli | peerdrop-py | clean-room-sender | clean-room-receiver |
| --- | --- | --- | --- | --- | --- |
| `transport.window` | Read the transport's settings. The wire does not show why a sender waits | by hand | by hand | by hand | by hand |
| `route.fail_closed` | Give the peer a relay that is not on its own list, and greet it with private_only. No peer of the kit has a relay | by hand | by hand | by hand | by hand |
| `route.before_dialling` | Capture the traffic of a peer with each policy, from before it starts. `scripts/route-capture.sh` does it for `peerdrop`, and `scripts/network-change.sh` does it while a device leaves its network | by hand | by hand | by hand | by hand |
| `route.no_relayed_bytes` | Capture the traffic while the direct path is blocked, as `scripts/route-capture.sh` does. A browser shows that it refuses the policy | by hand | by hand | by hand | by hand |
| `progress.rate` | Count the progress messages of a long transfer | by hand | by hand | by hand | by hand |
| `result.saved` | That the bytes outlast a loss of power needs a look at the code, or such a test | rest by hand | rest by hand | – | rest by hand |
| `result.no_names` | Offer a name that is taken, and read every message | rest by hand | rest by hand | – | rest by hand |
| `token.storage` | Read the file's permissions on each system | by hand | by hand | unsupported | unsupported |
| `receive.remote_strangers` | Offer over a relay, a VPN or from a public address. `scripts/nearby-check.sh` does it for `peerdrop` over a VPN | by hand | by hand | – | by hand |
| `receive.reserve` | Offer two transfers at once that fit only alone to a receiver on a small drive: the second is declined. The kit cannot set how much a drive has left | by hand | by hand | – | by hand |
| `receive.contained` | Swap a folder for a link during a transfer | by hand | by hand | – | by hand |
| `receive.quarantine` | Read Zone.Identifier on Windows and com.apple.quarantine on macOS | by hand | by hand | – | by hand |
| `link.policy` | Capture the traffic for a link with r, a and h hints | unsupported | rest by hand | rest by hand | rest by hand |
| `nearby.advertise` | Browse for `_peerdrop._udp.local.` and read its TXT record. `scripts/nearby-check.sh` finds `peerdrop` by it on a network without internet | rest by hand | rest by hand | – | rest by hand |
