# Test your PeerDrop implementation

The files in [`fixtures/`](fixtures/) say, in JSON, what the specification demands. They need no Waft code and no Rust. Pass them all, then exchange real files with the `peerdrop` program.

**A new peer speaks [version 2](peerdrop-v2.md).** One command checks it: go to [Check a version 2 peer](#check-a-version-2-peer). [§12 of its specification](peerdrop-v2.md#12-vectors) lists its files, and [`scenarios-v2.json`](fixtures/scenarios-v2.json) has its conversations.

In this guide, § is a section of version 2, and "v1 §" one of [version 1](peerdrop-v1.md). The files of version 1 are:

| File                                                                     | What it holds                                                      | Needs a network |
| ------------------------------------------------------------------------ | ------------------------------------------------------------------ | --------------- |
| [`control.json`](fixtures/control.json)                                  | Exact bytes of every control message, and frames to refuse         | No              |
| [`data.json`](fixtures/data.json)                                        | Exact data streams: fresh, resumed, unknown length, and broken     | No              |
| [`tokens.json`](fixtures/tokens.json)                                    | `token_id` and `mac` for fixed secrets, and proofs to refuse       | No              |
| [`links.json`](fixtures/links.json), [`paths.json`](fixtures/paths.json) | Links and paths to take and to refuse                              | No              |
| [`scenarios.json`](fixtures/scenarios.json)                              | Whole conversations, step by step. The script plays the other peer | Loopback only   |

The files of both versions are deterministic: the same result each time, with no internet. A **live** test is a transfer between two programs on a real network. Its result also depends on that network, so it is run apart from these.

## Run them on this repository

```sh
cargo test -p peerdrop          # the fixtures and scenarios against the Rust SDK
SCENARIO=a_wrong_trailer cargo test -p peerdrop --test scenarios    # one scenario
uv run --project interop/python pytest interop/python    # the same files against the Python implementation
uv run --project interop/python python interop/python/live.py --peer target/debug/peerdrop    # live: Python and the Rust program, both ways
uv run --project interop/python python interop/python/live_v2.py --peer target/debug/peerdrop    # the same for version 2
```

`python scripts/check.py` runs all of them except the version 1 `live.py`, and CI runs that command on Linux for every code pull request (and on Linux, Windows and macOS on `main`, nightly, or with the `full-ci` label).

## Write a runner for the scenarios

Each scenario has a `role`, which is what **your** implementation plays, a `setup` and `steps`. The script is the other side: it writes its own frames and streams, so that it can also break the rules. Ours are [`scenarios.rs`](../../crates/peerdrop/tests/scenarios.rs) and [`script.py`](../../interop/python/peerdrop_kit/script.py), with about 400 lines of Python.

**Setup.** Everything is optional.

| Field           | Meaning                                                                                                                                          |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| `unknown_peers` | `refuse`: offers without a token are refused, and the peer is not discoverable. Otherwise such offers go to the person                           |
| `person`        | `yes` (if absent), `no`, or `waits`: no answer until a `person` step. After a step `yes`, every later answer is yes                              |
| `tokens`        | By name: `grant`, `target`, `max_uses`, `expired`. All are `auto_accept`, but the person above is still asked. `target` is a folder in the inbox |
| `share`         | By name: the `files` and `text` behind a pull token with that `target`. The name is no folder: the offer has `a.txt`, not `album/a.txt`          |
| `max_bytes`     | The receiver's own limit for a transfer                                                                                                          |
| `files`         | For an initiator: the files it has to send                                                                                                       |

Contents are `{"text": "..."}` or `{"pattern": n}`: `n` bytes, of which byte `i` is `(i * 7 + i / 251) mod 256`, with whole-number division.

**Steps.** `on` names the script's connection. Its first letter is the peer, so `a` and `a2` are two connections of one peer, and `b` is another peer. In version 2, `a/1` is another control stream of the connection `a`: every step works on it as on the first one.

| Step                | The script                                                                                                                                                                                                                                                               |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `connect`           | Connects to your acceptor and opens the control stream                                                                                                                                                                                                                   |
| `start`             | Has your initiator connect, greet, and `send` files or `fetch`. `delivery` is the `delivery_id` to use, `token` the one in its link. The script accepts the connection. Your initiator makes one attempt and does not retry                                              |
| `say`               | Sends this message                                                                                                                                                                                                                                                       |
| `hear`              | Reads one message. It must have these fields with these values; it may have others                                                                                                                                                                                       |
| `closed`            | Expects the end of the control stream or the connection, with no message before it                                                                                                                                                                                       |
| `refused`           | Expects that, or a `decline` or `cancel`                                                                                                                                                                                                                                 |
| `stream`            | Sends one data stream with `content` from `offset`. `send`: only this many bytes of it, and no trailer. `end`: `finish` (if absent), `reset`, or `open`. `before_header`: sends nothing before the end. `flags`, `trailer: "wrong"` and `body_len` replace what is right |
| `receive`           | Reads one data stream to its end. Header, bytes from `offset` and trailer must be exact                                                                                                                                                                                  |
| `reset`             | Resets the data streams it left `open`                                                                                                                                                                                                                                   |
| `finish`, `hang_up` | Ends its side of the control stream; closes the connection                                                                                                                                                                                                               |
| `files`, `has_file` | Waits until your receiver's inbox holds exactly these finished files; or at least these                                                                                                                                                                                  |
| `file_count`        | Counts them                                                                                                                                                                                                                                                              |
| `asked`             | Waits until your person was asked about this many offers                                                                                                                                                                                                                 |
| `unfinished`        | Waits until your receiver wrote at least this many bytes of unfinished files; with `0`, until it has none                                                                                                                                                                |
| `person`            | Your person answers `yes`, or `cancels`                                                                                                                                                                                                                                  |
| `revoke`, `forget`  | You revoke that token; you forget every delivery                                                                                                                                                                                                                         |
| `restart`           | Your process dies and starts again, with the same key and stored state. It dies only after it stored the result of every file in the inbox: a crash just before that may forget the item (§9.3, v1 §3.7)                                                                          |
| `parts_kept`        | After a restart, a receiver that announces `pause` or `bao_ranges` still has unfinished bytes (§4.3)                                                                                                                                                                     |
| `silence`           | Sends nothing for this many seconds                                                                                                                                                                                                                                      |
| `report`            | What your initiator tells its user: for each path an end from §6.8 or v1 §3.2 (`failed:` with the reason), and `declined` and `cancelled`. Version 2 also has `other_delivery`: a fetch asked for one delivery, was offered another and took nothing                                                                                                                                           |

**`"active"`.** Your receiver may still write down an attempt after its connection ended, and then `delivery_status` is rightly `"active"`. If a `hear` wants another `state`, and that peer made an offer before, the script waits half a second and sends the `delivery_check` again, for up to 20 seconds. A peer that made no offer must never hear `"active"`.

**Values.** `"*"` is anything that is there. `null` is absent. `"$name"` takes the first value it meets and must equal it from then on; in `say` it stands for that value. `{"$digest_of": content, "length": n}` is the BLAKE3 digest of the first `n` bytes. `{"$prove": ...}` is an `auth` for that token and operation, on the latest `challenge` of that connection or the one it names; `swapped` swaps the two peer ids, and `holder` names another peer. `{"$proof": ...}` is an `auth` that must be right. Items have no order: find one by its `id`, or by its `path` or `text` while the `id` is a name without a value.

In every message, check also that no local path of yours is in it (§6.8, v1 §3.2).

**Version 2** (`scenarios-v2.json`) uses the same setup and steps over `/peerdrop/2`, and these:

| Setup or step | Meaning                                                                                                                                                                            |
| ------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `takes`       | Setup: the paths your person wants. The rest is left out of `accept`                                                                                                                 |
| `start`       | Also `pipe`: files by name whose length your initiator does not know. `token: true`: the link has a token, which no baseline peer can check. A name: the link has that token. `labels: false`: your initiator meets a peer by code, so it names neither itself nor its device                                          |
| `$prove`, `$proof` | As above, with the fields of §8.3: `transfer_id`, `stream` (the number of the control stream that `on` names, if left out, §2.1) and `direction` (`initiator_to_acceptor` if left out). In `$prove`, `mac` replaces the right one |
| `connect`     | Your peer uses no relay in these scripts, so it can keep every policy. Use only local network addresses (§9.1), here and in the link of `start`: a script that says `local_only` is on no other, such as that of a VPN |
| `closed`      | With a number: the connection closes with this code (§3.5), and no message comes before that                                                                                        |
| `raw`         | Sends these bytes, in hex, on the control stream                                                                                                                                     |
| `operation`   | `opens`: the script opens the control stream that `on` names. Nothing is sent yet. `comes`: your peer opens it |
| `broken`      | Your peer reset this control stream with this code, and said nothing on it before. The connection stays |
| `second`      | Opens another control stream and sends a byte. Your peer must stop it with this code                                                                                                |
| `stream`      | Also `hex`: the whole stream, as it is. `mode` replaces the mode byte                                                                                                              |
| `send_ranges` | Sends every range of `item` that your receiver asked for, in its last `accept` and in each `range_request` from now on, until your receiver says something else. `change` breaks the stream that holds `group`, for `times` streams: `flip` (its last byte), `cut` (bytes at its end), `add_hex`, `hold` (it stays open, and the step ends there) |
| `receive`     | Also `range`: the stream must be exactly that range in mode 1 |
| `start`       | Also `digests`: your sender gives the `blake3` of each file in its offer |
| `stopped`     | Your receiver stopped the stream that was left `open` last, with this code                                                                                                          |
| `stop`        | Takes the next data stream and stops it with this code                                                                                                                              |
| `receive`     | Also `body_len: "unknown"`. `or_whole`: the whole file from `0` is right too. `short`: the header, then a normal end before the file is complete                                    |
| `person`      | Also `pauses`: your person pauses the whole transfer. `{"pauses": [ids]}` and `{"cancels": [ids]}` stop only these items |
| `hear`        | Passes over every `progress`, unless it wants one: your peer may send it at any time. `closed` does the same |
| `silence`     | 40 s is less than the 60 s after which a receiver gives up (§3.4), and twice 40 s is more |
| `change`      | Writes other content into a file that was offered                                                                                                                                    |

`content` may also be `{"hex": "..."}`. `asked` counts the offers that reached your person.

## Check an app name

Read [the list](fixtures/experiments-v2.json) directly or run the kit offline.

```sh
uv run --frozen --project interop/python python interop/python/kit.py --reservations
```

This prints one JSON object without starting an adapter. Version 1 has a sorted
`reserved` list, a `retired` subset and two sets of examples, `app` and `invalid`.
Pin the list with the rest of the kit. If its version is unfamiliar, update the
reader before choosing a new name. Validate a proposed name against
`$defs.app_experiment` in the [schema](schema/peerdrop-v2.schema.json).
The [extension process](../extensions.md#choose-an-app-name) explains how to version
it. This check grants no capability and needs no directory.

## Check a version 2 peer

The **verification kit** runs one command against your program, with no internet, and prints one JSON report. It plays the other peer over loopback: the conversations, the malformed frames, the limits and the paths of `fixtures/*-v2.json`, and it checks every message of your peer against the [schema](schema/peerdrop-v2.schema.json). It needs [uv](https://docs.astral.sh/uv/).

See the [driver boundary](conformance/driver.md) for loopback and simulated checks.

```sh
uv run --project interop/python python interop/python/kit.py --role minimal-receiver -- YOUR_ADAPTER
```

| To check | Adapter |
| --- | --- |
| The `peerdrop` program | `python interop/python/adapters/peerdrop_cli.py target/debug/peerdrop` |
| The Python implementation | `python interop/python/adapters/python_peer.py` |
| [The web page](../../interop/web/peer), in Chromium | `python interop/python/adapters/browser_peer.py SITE`, with `--relay URL --jobs 2` for the kit. `--downloads` after `SITE` takes its storage away |

The Python implementation asks for ranges (§7.4) only for a file of at most 4 MiB, and goes on from the end of its part for a larger one: its hashing is pure Python and slow. The checks use small files, so this does not change its results.

[The published reports](compatibility/README.md) have the results of three peers.

`--only TEST_ID` runs one check, or those of a pattern such as `'limits.*'`. `--report FILE` writes the report there and prints only its summary and failures. `--list` prints the checks of a role.

### Roles

See [compatibility profiles](conformance/profiles.md) to check direction, transport and storage before choosing a role.

| Role | What your peer claims |
| --- | --- |
| `minimal-sender` | It connects and sends. No capability is needed |
| `minimal-receiver` | It is connected to and receives. No capability is needed |
| `full-peer` | It sends and receives, with all seven capabilities |
| `browser-peer` | A web page that sends and receives |
| `agent-cli` | A program that works without a person: `token`, `fetch` and `delivery` are needed |

[The table of rules](conformance/rules-v2.md) says for each rule and role whether it is **mandatory**, **optional** or **inapplicable**. Programs read [`rules-v2.json`](conformance/rules-v2.json). An optional capability that your peer announces binds it like a mandatory one: it has to work.

**Recovery follows from what your peer does, not from its role.** The kit kills your peer and opens it again. `recovery.eligible` in the report is true only if a file that was called `saved` is still there, and a retry went on from the part that was kept. A browser that keeps its files in OPFS can show this like any other peer. A peer that hands its files off says so in `describe`: it has to answer `received`, and shows no recovery.

### The report

[`conformance-report-v1.schema.json`](schema/conformance-report-v1.schema.json) has every field.

| Verdict | Exit | Meaning |
| --- | --- | --- |
| `pass` | 0 | Every rule that binds your peer was shown to hold. `by_hand`, beside the verdict, lists the rules that only a person can check, and how: check them, or name them as open |
| `fail` | 1 | A check failed |
| – | 2 | The kit could not run: the role, the check or the adapter is wrong |
| `incomplete` | 3 | Nothing failed, but your peer, its adapter or the kit does not show a rule yet. `reason` says which |
| `partial` | 0 or 3 | You used `--only`. 3 if a check was unsupported. It says nothing about the role |

Every failed check says what to do next:

```json
{
  "test_id": "scenario.a_file_is_sent",
  "status": "fail",
  "spec_section": "§1.1",
  "reason": "the data stream (step 6: {\"on\": \"a\", \"receive\": ...})",
  "expected": "100 bytes: 50444432...",
  "actual": "100 bytes: 50444432...",
  "next_command": "uv run --project ... kit.py --role minimal-sender --only scenario.a_file_is_sent -- ..."
}
```

A rule with `later` in the matrix waits for the ticket that builds it, and is `unsupported` until the kit can check it.

### Write an adapter

An adapter is a program that drives your peer. The kit starts it once for each check, writes one JSON object per line on its stdin, and reads one per line from its stdout. Its stderr is shown if a check fails. [`python_peer.py`](../../interop/python/adapters/python_peer.py) is an example for a library, and [`peerdrop_cli.py`](../../interop/python/adapters/peerdrop_cli.py) one for a command.

Run the CLI adapter only in the kit's disposable homes. For `forget`, it removes delivery records and pending save intentions there. This tests how the peer behaves after expiry. It does not test the expiry timer. For `digests`, it interrupts a rate-limited send to a temporary receiver once the CLI writes its sent marker. It replaces the destination in the test transfer record and runs `retry --accept-copy` against the kit peer. These checks depend on the CLI's record format and marker names.

A request is `{"id": 1, "op": "open", ...}`. Answer with the same `id` and one of `{"result": {...}}`, `{"unsupported": "why"}` or `{"error": "what broke"}`. Say `unsupported` for what your peer cannot do: never make up a result.

| `op` | Fields | What it does, and its result |
| --- | --- | --- |
| `describe` | – | `name`, `version`, and `storage`: `durable` if your peer knows that a file is saved, `handed_off` if it gives files to something else, such as a browser's downloads. Of such a peer the kit asks for no unfinished parts, lets it leave out empty folders and drop the folders of a path, and says `unsupported` where a check needs what it knew before a restart. Optional `experiments`: the `x-` capabilities of §11 that your peer implements, even if off by default. The kit runs the checks of an experiment, such as that its fields are malformed when not negotiated, only on a peer that lists it; for others it says `unsupported` |
| `open` | `side`, `home`, `inbox`, `strangers`, `max_bytes` | Starts your peer, with its key and state in the folder `home`. The same `home` again is the same peer. An `acceptor` listens, shows its finished files in the folder `inbox` (unfinished ones may be there only under a folder `.peerdrop-partial`), and returns `peer_id` and `addresses` (`ip:port`). `strangers`: `ask` the person, or `refuse` them. `max_bytes` is its cap for a transfer, or null. An `initiator` returns `{}` |
| `answer` | `question`, `accept`, `paths` | The person answers an `asked` event. With `paths`, they take only those |
| `send` | `peer_id`, `addresses`, `token`, `paths`, `pipe`, `delivery_id`, `labels`, `digests` | Starts one attempt to send the files `paths`, and answers before it ends. `pipe` has a `name`, and a `file` to read as a source of unknown length. With a `token`, the link had that token: a peer without `token` refuses it and reports each file as `not_delivered`, so it is not `unsupported`. `labels: false`: a meeting by code. `digests`: offer each file with its `blake3`. Fields that do not apply are null |
| `fetch` | `peer_id`, `addresses`, `token`, `delivery_id` | Starts one attempt to fetch what that peer shares into the folder `inbox`, and answers before it ends. With a `delivery_id`, it goes on with that delivery. Nobody is there to agree to another one |
| `cancel` | `delivery_id`, `item_ids` | The person stops the transfer, or only these items if `item_ids` is not null |
| `pause` | `delivery_id`, `item_ids` | The same, but what arrived is kept |
| `unfinished` | – | `files` and `bytes` of unfinished files on the disk now |
| `grant` | `grant`, `target`, `expired`, `max_uses`, `max_total_bytes`, `peer`, `first_peer`, `text` | Issues a token, and returns its secret as `token` (`pdt_...`). `grant` is `push` into the folder `target`, or `pull` of the file `target`, and of `text` as a small file if it is not null. The person is still asked about each push. `expired`: its time is over when you answer. The limits are null or false if there are none: uses, bytes, the one peer id, or only the first peer that uses it. Say `unsupported` for a limit that your peer does not have |
| `revoke` | `token` | Ends that token at once |
| `forget` | – | Your peer forgets every delivery, as it may do with old ones (§9.3), and keeps its unfinished files |
| `vector` | `kind`, `input` | Computes one thing: `link`, `link_hints`, `fingerprint`, `labels`, `route`, `snapshot`, `token` or `proof`. [`checks.py`](../../interop/python/peerdrop_kit/checks.py) has the fields. `{"invalid": true}` refuses the input |
| `crash` | – | Ends your peer and the adapter at once, as a crash would. No answer. The end of stdin means the same |

Two lines come by themselves, `asked` and `ended`:

| Event | Meaning |
| --- | --- |
| `{"event": "asked", "question": "..."}` | Your person is asked about an offer. `question` is a name of yours |
| `{"event": "ended", "items": {"a.txt": "saved"}, "declined": null, "cancelled": false}` | What `send` or `fetch` tells its user. `items` has an end from §6.8 for each path, and `failed:` with the reason. `other_delivery`: `true` if a fetch asked for one delivery and was offered another. `declined` is the reason also if your own side refused, such as `too_large` for a file over the other peer's cap. Leave `declined`, `cancelled` or `other_delivery` out if your peer does not tell it |

The kit reaches a peer by a direct local address. **A peer in a browser is only reached by a relay.** With `--relay URL`, the kit also waits at that relay. `open` and `send` then have `relay` with this URL, your peer has to use the same one, and it leaves `addresses` out. `cargo run -p peerdrop-web --example web -- relay` runs one for this device alone, and prints its URL. It has no encryption of its own, so a link leaves it out: use the field.

### Add a check

1. **A conversation:** add it to `scenarios_v2.py`. It is a check named `scenario.NAME` by itself. **A vector:** a new case in a fixture file that the kit reads is a check too. Anything else goes into `checks.py`.
2. Name the check at the rule it shows, in `checks` of `rules-v2.json`. A test fails until you do.
3. When a rule is fully covered, delete its `later`. Then run `uv run --project interop/python python interop/python/kit.py --write-docs`.
4. If the peer has to do something new, such as pause, add an `op` to `remote.py`, to both adapters and to the table above. Until then the check is `unsupported`.
5. `adapters/python_peer.py` says `unsupported` for every vector that has no v2 code. Add yours to its `vector`.

The kit keeps out of the peer what it should find by itself: capabilities come from the peer's `hello`. `tests/broken_peer.py` breaks a peer on purpose, and `tests/test_kit.py` proves that the kit notices.

## Which test proves which rule of version 1

For version 2, [the table of rules](conformance/rules-v2.md) says it. The numbers are those of v1 §6. Names without a file are scenarios. What a script cannot arrange from outside is a test of the Rust SDK, and is described here so that you can write your own.

| v1 §6                      | Deterministic tests                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1. Control framing         | `control.json`. `a_send_that_is_confirmed`, `a_fetch`, `an_accept_of_an_item_never_offered`, `an_accept_past_the_end`, `an_accept_with_no_digest`, `an_accept_of_nothing`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| 2. Data streams and resume | `data.json`. `a_cut_file_goes_on_where_it_stopped`, `a_sender_may_start_over_instead_of_resuming`, `a_sender_goes_on_from_a_good_part`, `a_sender_starts_over_on_a_damaged_part`, `a_wrong_trailer`, `a_digest_the_offer_gave_is_checked`, `flags_that_are_not_zero`, `a_length_nobody_knew`. SDK: `a_damaged_part_starts_again_from_the_beginning` changes a byte in the middle of the receiver's part on disk                                                                                                                                                                                                                                                                                                                                                                                                                       |
| 3. Capability tokens       | `tokens.json`. `a_send_that_proves_its_token`, `a_proof_without_a_greeting`, `a_proof_on_a_spent_challenge`, `a_wrong_proof_spends_the_challenge`, `a_proof_from_another_session`, `a_proof_with_swapped_peers`, `a_proof_of_another_peer`, `a_badly_formed_proof`, `a_push_token_does_not_fetch`, `a_pull_token_does_not_push`, `an_expired_token`, `a_revoked_token`, `revoking_stops_what_runs`, `revoking_ends_an_offer_that_waits`, `a_path_out_of_the_folder_is_left_out`                                                                                                                                                                                                                                                                                                                                                       |
| 4. Links                   | `links.json`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| 5. Paths and abuse         | `paths.json`. `a_taken_name_is_never_written_over`, `a_stranger_is_refused`, `a_private_peer_hides_its_profile`, `a_private_peer_greets_without_a_name`, `a_visible_peer_answers_a_probe`. SDK: `a_link_inside_the_folder_leads_nowhere`, `idle_strangers_make_room_for_the_next_peer`, `a_long_frame_fails_on_its_length_alone`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| 6. Interop                 | Live: `interop/python/live.py`, `scripts/peerdrop-clean-room.sh`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| 7. Negotiation             | `a_receiver_that_tells_its_progress`, `an_offer_without_a_greeting`, `nothing_resumes_without_a_greeting`, `a_sender_without_resume_is_asked_for_everything`, `a_peer_without_fetch_is_not_asked`, `a_receiver_without_tokens_gets_no_proof`, `a_fetch_before_the_greeting`, `a_check_before_the_greeting`, `an_unknown_message`, `another_protocol_version`, `an_unknown_kind_is_left_out`, `an_item_left_out_is_skipped`, `ending_the_control_stream_early_ends_the_transfer`                                                                                                                                                                                                                                                                                                                                                       |
| 8. Deliveries              | `complete_is_lost_and_the_delivery_is_found`, `complete_may_answer_an_offer`, `only_the_failed_item_is_sent_again`, `a_retry_may_offer_only_the_failed_item`, `a_changed_item_is_another_delivery`, `a_delivery_stays_with_its_folder`, `no_token_is_another_target`, `a_newer_token_for_the_folder_goes_on`, `nothing_left_to_take_says_how_each_item_ended`, `another_peer_learns_nothing`, `a_forgotten_delivery_is_unknown`, `two_attempts_at_once_save_one_copy`, `a_receiver_that_crashed_takes_the_retry`, `a_share_is_fetched_again_by_its_id`, `a_fetch_that_had_everything_says_so`, `a_fetch_that_gets_another_delivery_takes_nothing`. SDK: `a_crash_after_the_save_leaves_the_saved_file_alone`, `arrived_is_final_and_no_name_is_kept`                                                                                  |
| 9. Results and cancel      | `received_is_not_called_saved`, `a_skipped_item`, `a_full_disk`, `a_file_too_large`, `a_save_that_failed`, `a_status_nobody_knows`, `a_reason_nobody_knows`, `a_decline`, `a_decline_nobody_knows`, `no_word_after_the_last_byte_is_unconfirmed`, `no_answer_to_the_offer_is_not_delivered`, `folders_and_texts_need_no_stream`, `a_reset_before_the_header_still_gets_a_result`, `a_second_stream_for_one_file_counts`, `a_cancel_before_the_answer`, `a_cancel_before_the_answer_is_at_once`, `a_cancel_overtaken_by_its_reset`, `a_cancel_keeps_what_is_saved`, `a_cancel_after_the_last_save_changes_nothing`, `the_receiver_cancels`, `a_sender_cancels`, `a_cancel_that_came_too_late`, `a_cancel_nobody_answers`. SDK: `a_cancel_during_the_last_step_lets_it_finish` holds the final rename back until the cancel has arrived |
| 10. Token uses             | `two_race_for_one_use`, `a_declined_offer_gives_the_use_back`, `a_spent_use_goes_on_and_saves_once`, `a_text_whose_offer_was_lost_is_offered_again`, `a_declined_text_stays_spent`, `a_holder_that_never_confirms_gets_one_delivery`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| 11. Storage                | `a_known_size_below_the_limit`, `a_known_size_at_the_limit`, `a_known_size_above_the_limit`, `an_unknown_size_below_the_limit`, `an_unknown_size_at_the_limit`, `an_unknown_size_above_the_limit`, `a_body_length_that_disagrees`. SDK: `two_transfers_that_fit_only_alone_do_not_both_start`, `a_stream_of_unknown_length_stops_when_the_drive_is_full`, `the_limit_holds_to_the_byte`, `unfinished_files_do_not_pile_up`                                                                                                                                                                                                                                                                                                                                                                                                            |

The test `the_guide_names_every_scenario` fails when a name here is wrong or a scenario is missing.

## Exchange real files

Install the program (see [its README](../../crates/peerdrop-cli/README.md)), then, with yours as the other side:

1. `peerdrop serve`, and `peerdrop token create --into ./inbox --link-file inbox.secret`. Send to that link. Send the same delivery again: there is still one copy.
2. `peerdrop token create --share ./album --link-file album.secret`. Fetch it.
3. `peerdrop send ./album --to your.secret` and `peerdrop fetch --from your.secret --into ./got` against yours.
4. Stop either side in the middle of a large file, start it again, and go on with `peerdrop retry ID`. The reply has `resumed_bytes`.

Test once on one machine with `--local`, once between two machines on one network, and once over the internet. Those are three results: one does not stand for another.

Waft itself is checked this way by `node scripts/peerdrop-app-check.mjs <folder with waft.exe and peerdrop.exe>` (the real desktop app against the command and the Python implementation) by `e2e/peerdrop.spec.ts` (the browser against the command), and by `node scripts/peerdrop-android-check.mjs <path to peerdrop>` (a debug build on a phone or emulator against the command). One recommendation it doesn't follow yet: its endpoint, shared with Waft's own protocol, lets one stream run 16 MiB ahead (8 MiB on phones) where §2.2 recommends 2 MiB, so a burst of loss on a fast, lossy network may end a connection. The transfer then carries on from where it stopped when it is tried again.

### Check an app's choices

Nobody has run these two checks against an app yet, Waft included.

- If the app enables [reuse for paired peers](peerdrop-v2.md#96-reusing-what-a-peer-sent-before), do not opt in to reuse separately. Pair a sender and save a file it sends. Unpair the sender, then let it send the unchanged file to the same folder and path with a valid token and a new `delivery_id`. Accept the offer. The receiver must ask for the whole file.
- If the app enables [experiments](peerdrop-v2.md#11-extensions-outside-v20) for everyone, check the public decision and the warning where each is used. For receive grants, send an ordinary offer from a paired device without a grant. The receiver must ask. Give a grant and send a new offer fully covered by it. The receiver must accept without asking.

## Take an upload as a holder

A `hold_upload` vector has the input of `hold_room` and `sealed_hex`, the whole sealed file, made with test keys only. Each of `steps` has a `message`, as in `hold_room`, or an `upload`. Answer with `replies`, one for each step.

- **Every step:** open your store again from the disk, as a new process does. Use `now_ms` as the time, `free` as the free bytes, and `app` as what your app says.
- **`message`:** answer with the whole reply. Run the `commit` code that a real sender reaches, on the file that is on your disk.
- **`upload`:** `offer` comes on the same session as the last `reserve` of this case from the same `from` with the same `hold_id`, if you answered that with `reserved` or `partial`. If you decline it, answer `{"declined": true}`. Otherwise say the offset that you accept from. The bytes of `sealed_hex` from there to `until` arrive, and the stream ends. If that is the whole file, the digest of all that arrived comes behind it. With `inverted` all bits of these bytes are flipped. Answer with `{"accepted_from": ..., "kept": ...}`: that offset, and how many bytes are on your disk then.

A case with `needs` is only for a peer that has what it names: `standby` is a holder that keeps a copy on standby. An adapter of a peer without that answers `unsupported`. The kit reports the case as skipped with the status `unsupported`, never as `pass`.

## Play the pairing scenarios

[`pairing-v2.json`](fixtures/pairing-v2.json) is about the experiment of [§11.3](peerdrop-v2.md#113-pairing-x-pake-pair), so the kit does not run it. Every device in it runs the implementation under test. `names` are the devices, and what each one calls itself. All of them listen, hide from strangers, and take nothing from them. Each scenario starts with new devices that trust nobody.

[`preview-v2.json`](fixtures/preview-v2.json) is about the experiment of [§11.5](peerdrop-v2.md#115-previews-x-preview). The kit runs its `pictures` as `experiment.preview.*` vectors, and only for a peer whose `describe` lists `x-preview` in `experiments`. For any other peer they are `unsupported`.

[`metadata-v2.json`](fixtures/metadata-v2.json) is about the experiments of [§11.4](peerdrop-v2.md#114-metadata-x-exec-mode-and-x-symlink). The kit runs its `malformed_items` and `well_formed_items` as `experiment.metadata.*` vectors of the kind `metadata_item`, and only for a peer whose `describe` lists the experiment that the item is about in `experiments`. The input has the `item`. An adapter reads an offer of that one item with the capability negotiated, and answers with `valid`. The targets, the chains and the modes are for a peer's own tests.

[`text-intent-v2.json`](fixtures/text-intent-v2.json) is about the experiment of [§11.10](peerdrop-v2.md#1110-what-to-do-with-a-saved-text-x-text-intent). The kit runs its `texts` as `experiment.text_intent.*` vectors of the kind `text_intent`, and only for a peer whose `describe` lists `x-text-intent` in `experiments`. The input has the `item`, and the saved bytes in `hex`, followed by the letter `x` up to `fill_to` bytes if that is there. An adapter answers with the `action` whose button it would offer, or `null` for none. It never does the action.

[`relay-list-v2.json`](fixtures/relay-list-v2.json) is about the experiment of [§11.8](peerdrop-v2.md#118-volunteer-relays-x-relay-list). The kit runs its `entries`, its `merges` (each in the order given and in reverse) and its `copies` as `experiment.relay_list.*` vectors, of the kinds `relay_entry`, `relay_merge` and `relay_copy`, and only for a peer whose `describe` lists `x-relay-list` in `experiments`. An adapter answers `relay_entry` with `valid` and, for a valid entry, its `key`, `url`, `signed` and `expires`; `relay_merge` with the merged `entries`; `relay_copy` with `refused`, or with the number of valid `entries`. The copies that are long, the differences, the seeds and the messages are for a peer's own tests.

[`rendezvous-v2.json`](fixtures/rendezvous-v2.json) is about the experiment of [§11.12](peerdrop-v2.md#1112-meeting-by-code-across-networks-x-rendezvous). The kit does not run it: a peer's own tests do. Its `about` says what each list holds. A volunteer answers each row of `volunteer` with a clock that the test sets, and starts anew for each row.

[`hold-v2.json`](fixtures/hold-v2.json) is about the experiment of [§11.11](peerdrop-v2.md#1111-holding-on-a-chosen-device-x-peerdrop-hold). The kit runs its `permissions`, `placements`, `results`, `sealing`, `upload_frames`, `conversations`, `rooms`, `uploads` and `pickups` as `experiment.hold.*` vectors, of the kinds `hold_permission`, `hold_placement`, `hold_result`, `hold_proof`, `hold_frame`, `hold_conversation`, `hold_room`, `hold_upload` and `hold_pickup`, and only for a peer whose `describe` lists `x-peerdrop-hold` in `experiments`. An adapter answers `hold_permission` with `valid` and, for a valid one, the seven required fields and any `seal_key` of §11.11 as `permission`; `hold_placement` with `allows`; `hold_result` with the `outcome`, or `null` for no result. For `hold_proof` it returns `valid` after checking the sender’s `evidence` against its own `reservation`, the actual sealed `size` and the measured `digest`. Local tests open the file itself. For `hold_frame` return `valid` for the wire shape of `message` before checking its signature or placement. For `hold_conversation` it is the `sender`, starts with nothing stored, and takes each of `steps` from the `recipient`, whom its person knows. It answers with `replies`, one for each step: the message, `null` for none, or `"malformed"`. `usable` are the ids of the permissions that it may use after the last step. For `hold_room` it is the `holder` with `totals` for what it takes, whose person knows only the peer `known`, and answers with `replies` in the same way. In each step `from` is the peer at the other end, `app` what its app says if it is asked, and `free` the free bytes of its disk. `hold_upload` is the same with a file, [as below](#take-an-upload-as-a-holder). For `hold_pickup` it is the recipient with the secret `seed`, has nothing saved or bound, and gave the permissions `live`. Its person knows the peers `known` and unpaired those in `blocked`, and `auto` says whether its route policy is `auto`. It answers with `replies` in the same way, and no offer follows a `ready`. What a peer `signs` is for its own tests.

| Step | What happens |
| --- | --- |
| `pair` | `who` starts a pairing with `with`, `by` `code` or `qr`, while `with` has that way open. `says` is what a person answers: `yes` (if left out), `no`, or `replace` after the warning about a changed key. `label` is the name a person gives the other device. `ends` is how it ended for `who`: `paired`, `declined`, or `key_changed` when `who` itself refused the new key. `warned` lists the device `with` if its question had the warning; otherwise it had none |
| `probe` | `who` probes `of`, and `hears` `profile` or `refused`. If `who` trusts `of`, it dials the id and the addresses that it kept |
| `offer` | `who` offers a file `to` a device, whose person `says` `yes` or `no`, or `waits` and says nothing. `asked` is whether that person was asked at all. `during` is a step that happens while the file arrives, or while the person thinks: use a file that does not end. `ends` is how it ended for `who`; `not_paired` means that it does not trust `to` and did not connect |
| `trusts` | Whom each device has as `paired`, or with `count` only how many |
| `unpair` | The person at `who` unpairs `of` |
| `new_key` | `who` is set up anew: another key, the same name, and no records. `old b` is its earlier key |
| `restart` | The process of `who` starts again, with its records |
| `files` | How many finished files a device has received |
| `at_once` | All `steps` run at the same time. `wins` says how many of them end as `paired`, if not all. `one_code`: they use the same code |

In a pairing by code, check too that both people see the same number.
