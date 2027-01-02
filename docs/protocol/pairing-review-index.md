# Evidence for an independent review of spoken codes and pairing

**Review pending.** Both experiments stay off by default. This index maps behavior to existing
tests. It makes no assessment of cryptography and grants no approval to ship. Follow
[SECURITY.md](../../SECURITY.md) for private reporting. Use only generated inputs and temporary
homes. Omit codes, tokens, keys, links, local paths and peer identifiers from evidence.

The implementation baseline is [51ea4c9](https://github.com/Today20092/peerdrop/tree/51ea4c9b4f8eef19737e4d1a521e85c40ad46405).
The separate consent checks below are added after that baseline. Record both the reviewed
revision and any later changes when using this index.

## Where to reproduce each behavior

Read [§11.2 and §11.3](peerdrop-v2.md#112-meeting-by-code-x-short-code-and-x-pake-pair),
[§9.1](peerdrop-v2.md#91-who-may-offer) and [§8.2](peerdrop-v2.md#82-tokens).
Rust tests are in [v2_code](../../crates/peerdrop/tests/v2_code.rs),
[code state](../../crates/peerdrop/src/v2/code.rs) and [v2_pair](../../crates/peerdrop/tests/v2_pair.rs).
Python tests are in [test_v2_code](../../interop/python/tests/test_v2_code.py)
and [test_v2_pair](../../interop/python/tests/test_v2_pair.py).

| Behavior | Rust test | Python test |
| --- | --- | --- |
| Host opt-in, §11.2–3 | `it_is_off_until_the_host_turns_it_on`, `nobody_gets_around_the_switch_or_the_code` | `test_nobody_gets_around_the_switch_or_the_code` |
| Expired invitation, §11.2 | `wrong_old_and_unknown_codes_are_refused` | `test_lockout_and_restarts` |
| One use even with a persistent session, §4.2 and §11.2 | `a_kept_session_sends_once_by_its_code` | `test_a_code_lets_a_kept_session_send_once` |
| Attempts and use survive restart, §11.2 | `a_restart_gives_no_guess_back_and_no_second_use` | `test_lockout_and_restarts` |
| Both people decide, §11.3 | `every_scenario_ends_as_the_fixture_says` | `test_scenarios` with [pairing cases](fixtures/pairing-v2.json) |
| An unanswered pairing, §11.3 | `a_pairing_that_nobody_answers_was_not_declined` | `test_a_pairing_that_nobody_answers_was_not_declined` |
| Remembered peers still prompt, §9.1 | `the_person_is_asked_at_once_about_a_paired_peer_that_is_far_away` | See the push decisions below |
| Revoked identity, §9.1 | `an_unpaired_peer_stays_out_over_v1_as_well` | `test_an_unpaired_peer_stays_out_where_strangers_may_ask` |
| A separate grant, §8.2 and §11.3 | `a_pairing_and_a_token_are_two_ways_in` | `test_a_pairing_and_a_token_are_two_ways_in` |
| Pairing alone cannot fetch a share, §11.3 | No equivalent isolated Rust case recorded here | `test_a_pairing_opens_no_share` |

## What the second AI review found

An AI model that had not written this code reviewed both peers and §11.2 and §11.3 on
2027-01-01, for [#169](https://github.com/Today20092/peerdrop/issues/169). It is no review by
a person outside the project, and both experiments stay off by default. Every row is fixed in
both peers where both had it.

| Finding | Rule now | Rust test | Python test |
| --- | --- | --- | --- |
| A session that met by code could also `fetch` what the host shares without a token | A code invites one `offer` and no `fetch`, §11.2 | `a_code_invites_no_fetch` | `test_a_code_invites_no_fetch`, `test_a_code_takes_no_token_away_from_a_fetch` |
| A link's secret was proved over an empty challenge (Rust), or left out (Python), when the acceptor gave no `challenge` | The initiator stops before `x-pair`, §11.3 | `a_link_with_a_secret_needs_a_challenge`, `nothing_is_proved_without_a_whole_challenge` | `test_a_link_with_a_secret_needs_a_challenge` |
| In the Python peer, the code also invited an offer from the device that showed it | Only who typed the code is invited, §11.2 | `a_code_invites_no_offer_from_the_device_that_showed_it` | `test_a_code_invites_no_offer_from_the_device_that_showed_it` |
| A share that is no good point used up a guess, and its answer differed by slot | It is checked first, and is malformed for every slot, §11.2 rule 1 | `a_bad_share_costs_no_guess_and_tells_nothing` | `test_a_bad_share_costs_no_guess_and_tells_nothing` |
| The exchange had the frame limit of a `hello` or of a list | Effective `max_control_bytes`, §11.2 | `no_long_frame_is_read_in_the_exchange` | `test_the_exchange_has_the_frame_limit_of_both_hellos`, `test_an_acceptor_reads_no_long_frame_in_the_exchange` |
| The text did not say what an initiator keeps of a code | A hash of `w`, for 24 hours, §11.2 rule 3. Both peers did this already | `a_joiner_gives_a_false_host_three_guesses_at_most` | `test_a_joiner_stops` |
| The text did not say how an acceptor without a person uses up a link's secret | In one atomic step with the check, §11.3. The app does this: neither peer keeps these secrets | None, it is in the app | None, it is in the app |

## Rust and Python together

The columns name the **joiner** who enters the code and sends the offer. The other peer
shows the invitation. [Live checks](../../interop/python/live_v2.py) already cover the
first two rows and unpairing without a restart. The [invitation tests](../../interop/python/tests/test_v2_invitations.py)
exercise both code extensions with separate homes on loopback. Their `host` parameter
names the peer showing the code.

| Case | Rust joins Python | Python joins Rust |
| --- | --- | --- |
| Correct, wrong and used spoken code, matching number | `the_peer_says_owns_code` | `own_says_the_peers_code` |
| Pair by code or QR, probe, offer, unpair | `the_peer_pairs_with_own` | `own_pairs_with_the_peer` |
| Wrong, interrupted, wrong, then a correct fourth try refused, also across restart | `test_three_attempts` | `test_three_attempts` |
| One joiner restarts and changes hosts, sends no fourth share | `test_joiner_budget` | `test_joiner_budget` |
| Two correct exchanges overlap, one reaches a decision, a no spends the code | `test_one_use_even_after_no` | `test_one_use_even_after_no` |
| Already expired, or used before restart | `test_expired`, `test_used_after_restart` | `test_expired`, `test_used_after_restart` |
| Paired offer prompts after restart, refusal saves nothing, unpairing persists | `test_rust_offers_after_restart` | `test_python_offers_after_restart` |
| Paired fetch without a grant refused | `the_peer_pairs_with_own` | `test_python_offers_after_restart` |

Run the [full check](../../scripts/check.py) for both suites. To repeat just the invitation tests
use a current debug build of the command and [pair example](../../crates/peerdrop/examples/pair.rs).
Set `PEERDROP_CLI` to the command's path and run
`uv run --frozen --project interop/python pytest -q -rs interop/python/tests/test_v2_invitations.py`.
The tests bind both peers to loopback and disable multicast discovery before startup.
They refuse release binaries, which ignore `PEERDROP_TEST_LOOPBACK`. The command replaces
old codes at startup. The example beside it in `examples/` can reopen the same home or set
a zero lifetime. Without it, those Rust-host cases skip locally.

The interruption comes after the host counted the first share and before confirmation.
Restart means reopening durable state, with a new process for Rust and a new peer for Python.
These checks do not simulate power loss, expiry mid-exchange, loss of the final pairing
message or unpairing in the middle of a file. They do not exercise a device UI or assess
the cryptography. Both experiments stay off by default.

## Push decisions

[Loopback regression tests](../../interop/python/tests/test_v2_pair_consent.py) pin a generated
identity directly to isolate the decision after recognition. They do not open a pairing window.

| State on arrival | Decision and effect | Test |
| --- | --- | --- |
| Recognized, no grant, waiting | No payload saved or staged before consent | `test_recognition_still_needs_an_answer` |
| Same, person refuses | `user_declined`, no file | `test_recognition_still_needs_an_answer` |
| Same, unanswered until deadline | `no_answer`, no file | `test_recognition_still_needs_an_answer` |
| Same, person accepts | One verified file | `test_recognition_still_needs_an_answer` |
| Unpaired, restarted, no grant | `unauthorized`, no prompt | `test_removed_pairing_and_separate_grant_across_restarts` |
| Same, valid independent push grant | Eligible only at the granted folder. This host still asks. | `test_removed_pairing_and_separate_grant_across_restarts` |
| Grant revoked, restarted again | `token_invalid`, no additional prompt or file | `test_removed_pairing_and_separate_grant_across_restarts` |

```sh
uv run --frozen --project interop/python pytest -q interop/python/tests/test_v2_code.py::test_lockout_and_restarts interop/python/tests/test_v2_pair.py::test_a_pairing_opens_no_share interop/python/tests/test_v2_pair_consent.py
cargo test --locked -p peerdrop --test v2_code --test v2_pair
cargo test --locked -p peerdrop --lib a_restart_gives_no_guess_back_and_no_second_use
```

Manually check that an app closes its QR pairing window when the screen closes, presents the
right comparison to both people, and restores the correct identity after an OS restart.
Device UI and independent review remain outstanding. [Receiving permissions](https://github.com/Today20092/peerdrop/issues/181)
and [internet rendezvous](https://github.com/Today20092/peerdrop/issues/187) are separate proposals.
Neither follows from a test pass. Keep [the review gate](https://github.com/Today20092/peerdrop/issues/169)
open until independent review and a separate [maintainer decision](../extensions.md).

## Independent decision record

| Reviewed revision and scope | Independent reviewer and date | Evidence and limitations | Decision and conditions | Maintainer follow-up |
| --- | --- | --- | --- | --- |
| | | | | |
