# What this repo does

PeerDrop sends files between two programs and checks whether independent implementations follow
the same rules. This review covers the [ecosystem work](https://github.com/Today20092/peerdrop/issues/164) after `51ea4c9`. It assumes one
local test runner, two peers, six archived reports and small batches of sanitized observations.
Line numbers refer to the first review at `d8e44aa`, except where a later revision is named.

## Results on 26 December 2026

All findings below were fixed on the branch. This table names the first correction to each.

| Findings | Revision | Check |
| --- | --- | --- |
| 1–2 | `775a78c` | [Pair report](../../interop/python/tests/test_pair_matrix.py) and [directory](../../interop/python/tests/test_registry.py) |
| 3, 10 | `e600b05` | [Truncation and cancelled setup](../../interop/python/tests/test_binding_driver.py) |
| 4, 7 | `84fc076` | [Application events](../../interop/python/tests/test_app_contract.py) and [compatibility profiles](../../interop/python/tests/test_profiles.py) |
| 5–6 | `79328ab` | [Agent trials](../../interop/python/tests/test_agent_trial_results.py) and [transfer comparisons](../../interop/python/tests/test_transfer_comparison.py) |
| 8, 11 | `098e4b2` | [Local child receipts](../../interop/python/tests/test_sidecar.py) and runner cleanup |
| 9 | `26f4f36` | Both documentation tests in the [Rust CLI](../../crates/peerdrop-cli/src/main.rs) |

## Must fix

1. **Incomplete evidence can pass.** `interop/python/pair_matrix.py:144–159,182–213`
   - **Role.** The pair checker decides whether both directions passed.
   - **Problem.** Removing the verdict, binding context such as storage, or the kit version left a pass. A null `builds` field raised an exception. Both endpoints were labeled full peers although the published CLI role is `agent-cli`.
   - **Fix.** Require the versioned context, both actual roles and complete evidence for each direction. Reject malformed shapes and missing fields.
   - **Impact.** A partial report can be counted as a valid pairing of builds.

2. **A report can be credited to the wrong program.** `interop/python/registry.py:39–83`
   - **Role.** The directory connects an input file with a named implementation.
   - **Problem.** A synthetic reviewed Python report still gained verified status after changing its program name, its version to an unknown label or its storage to download handoff.
   - **Fix.** Match the expected program, role, storage and version before judging the evidence. Keep unknowns visible.
   - **Impact.** Readers could select a peer based on another program's storage and recovery results.

3. **A cut control frame looks complete.** `interop/python/peerdrop_kit/script.py:147–160`
   - **Role.** The runner reads a length and a JSON message.
   - **Problem.** An announced length of five followed by one byte and a normal stream end returned the same result as a clean close.
   - **Fix.** Distinguish an empty read between frames from an end inside a header or body. Stop with a test failure for either short frame.
   - **Impact.** A scenario expecting a clean close could accept a broken sender.

4. **Examples accept impossible consent and progress.** `interop/python/tests/test_app_contract.py:17–51`
   - **Role.** This verifier checks the host event sequence.
   - **Problem.** A received result with no offer passed. So did a decline with a null question and a negative byte count.
   - **Fix.** Require the right pending question, explicit selection, nonnegative progress and exactly one terminal event.
   - **Impact.** An agent could implement a state transition that the host must reject.

5. **A file name can enter a public result.** `scripts/trial_report.py:35–40,99–144`
   - **Role.** Trial summaries retain public reference identifiers.
   - **Problem.** A generated label ending in `.secret` survived the input check and was echoed.
   - **Fix.** Limit reference and tool categories to public identifiers, reject private file and address forms and never repeat rejected values.
   - **Impact.** A report author could accidentally publish a local name.

6. **Synthetic and physical trials share one total.** `scripts/trial_report.py:43–46,146–165`
   - **Role.** The report counts verified runs by task.
   - **Problem.** A generated result and a hardware result for the same task produced one combined success rate. A transfer version of `latest` was also treated as a reproducible build.
   - **Fix.** Separate trial groups by setup and require exact versions for transfer comparisons.
   - **Impact.** An example could change the reported result for a real device.

7. **A false feature claim can select a transport.** `interop/python/tests/test_profiles.py:13–38`
   - **Role.** The examples predict a common binding.
   - **Problem.** A full peer advertising no capabilities still produced an iroh recommendation.
   - **Fix.** Check the role's mandatory capabilities and storage constraints before selecting a candidate.
   - **Impact.** A caller could trust a capability claim that cannot hold.

8. **The host trusted the final word alone.** `interop/python/sidecar_host.py:73–96` at `aee9891`
   - **Role.** An example program controls a local child process over standard input and output.
   - **Problem.** A child could send an offer followed directly by a saved result. The host reported success.
   - **Fix.** Require the matching prompt and selection, the right file commit, then exactly one result.
   - **Impact.** An application copying the example could report a file the person never accepted.

9. **Two documentation checks failed.** `docs/README.md:11–16` and `skills/implement-peerdrop/SKILL.md:8` at `79328ab`
   - **Role.** Repository checks require a complete index and paths usable from the checkout root.
   - **Problem.** Six new guides were absent from the index. One skill path worked only relative to the skill.
   - **Fix.** Add all six pages and use the repository path in the skill.
   - **Impact.** The CLI tests block the change. An agent opening the guide from the root gets a missing file.

## Should fix

10. **Cancelled setup leaves an endpoint open.** `interop/python/peerdrop_kit/script.py:97–116`
   - **Role.** Relay setup opens an endpoint before waiting for it to be online.
   - **Problem.** Cancelling the online wait happens before the endpoint enters the runner's cleanup list. A cancelled test recorded zero calls to close.
   - **Fix.** Close the endpoint on a failed wait and exercise cancellation with a local double.
   - **Impact.** Subsequent jobs in the same process may inherit a still-open endpoint.

11. **One cleanup error skipped the other endpoint.** `interop/python/peerdrop_kit/script.py:695–698` at `aee9891`
   - **Role.** The runner owns the temporary endpoints used for the scripted side of each test.
   - **Problem.** A simulated peer that raised during shutdown closed only its own endpoint.
   - **Fix.** Register every endpoint's close operation before stopping the peer.
   - **Impact.** A failing test can leave resources open for the next test.

## Verification

The Linux run used `098e4b2528af038389651e4202f372262ecb8f5a`. The
[recorded exchange](2026-12-26-pair.json) identifies the actual executable by BLAKE3.
Its original source revision was unknown. Each direction delivered one generated 4 KiB file
over loopback. Both receivers' bytes matched and both senders saw a saved receipt. Both
hellos negotiated seven features. The sample uses a single push and does not exercise each
feature. The [directory](../protocol/compatibility/directory.md) remains separate.

| Program | Version | Role | Storage | Tested | Revision | Contract | Reported | Manual | Assessment |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| peerdrop-cli | 0.1.0 | agent-cli | durable | 2026-12-20 | ad485443f853 | d6b2613b49a0 | pass | 12 | historical |
| peerdrop-py | 0.1.0 | full-peer | durable | 2026-12-20 | ad485443f853 | d6b2613b49a0 | pass | 12 | historical |
| clean-room-sender | 0.1.0 | minimal-sender | durable | 2026-12-20 | ad485443f853 | d6b2613b49a0 | fail | 5 | failed |
| clean-room-receiver | 0.1.0 | minimal-receiver | durable | 2026-12-20 | ad485443f853 | d6b2613b49a0 | fail | 10 | failed |
| browser-durable | 0.1.0 | browser-peer | durable | 2026-12-20 | ad485443f853 | d6b2613b49a0 | partial | unknown | partial |
| browser-handed_off | 0.1.0 | browser-peer | handed_off | 2026-12-20 | ad485443f853 | d6b2613b49a0 | partial | unknown | partial |

The table is a snapshot of the archived reports. A current trial cannot make old reports current.
The [comparison tool](../../interop/python/compare.py) found no regression between the original
and revised sender runs for `scenario.a_file_is_sent` and `scenario.a_decline_user_declined`.
These two checks give a partial result on both revisions. In a fresh exported checkout the
[sender tutorial](../protocol/minimal-v2.md) produced exit codes 0, 1 and 0. The middle run used
the deliberate wrong trailer. The contract digest remained
`bf3eaaf441d26b04acb02ffe02d359ac8e7130b061d10f04ef8190ef61f56fb9`.

The [host tests](../bindings/application.md#reproduce-the-host-decisions) canceled an unanswered
offer and reported a save when a late cancellation crossed the commit. After a lost receipt or
a killed sender, a new process checked the same delivery and repeated the request without a
duplicate. In the [offline timeline](../protocol/offline-delivery-baseline.md),
`test_a_fetch_after_a_crash` and `test_the_sender_may_ask` both passed. They exercise recipient
restart and a delivery check while the peers can communicate.

On Windows 11, `python scripts/check.py` at `79328ab` ran 530 Rust tests. Only the two in
finding 9 failed. Both passed at `26f4f36`. At `dc10459` the desktop built the CLI, ran 41 host,
pair and directory tests successfully, transferred in both directions and passed
`pnpm --dir site check`. Chromium was unavailable for the browser step.

## Repeat the focused checks

From the root in Bash with uv and a built CLI, set `PEERDROP_CLI` to the executable. At
the tested revision the following run passed **345** cases. It includes every changed Python
test module plus the named controls. The command below uses the checkout's debug binary.

```sh
export PEERDROP_CLI="$PWD/target/debug/peerdrop"
uv run --frozen --project interop/python pytest -q \
  interop/python/tests/test_{agent_trial_results,app_contract,binding_driver,bridge_results}.py \
  interop/python/tests/test_{direct_stream_map,pair_matrix,profiles,registry}.py \
  interop/python/tests/test_{rendezvous_cases,route_selection,sidecar,transfer_comparison}.py \
  interop/python/tests/test_v2_{deadlines,pair_consent,preview}.py \
  interop/python/tests/{test_compatibility,test_agent_trials}.py \
  interop/python/tests/test_perf.py::test_missing_samples_and_failed_trials_are_incomplete_not_slower \
  interop/python/tests/test_v2_code.py::test_lockout_and_restarts \
  interop/python/tests/test_v2_pair.py::test_a_pairing_opens_no_share \
  interop/python/tests/test_v2_receipt.py::{test_a_fetch_after_a_crash,test_the_sender_may_ask,test_a_lost_path_pauses_or_closes_and_the_file_goes_on} \
  interop/python/tests/test_v2_contract.py::{test_routes,test_raw_frames,test_header_layout} \
  interop/python/tests/test_v2_fixtures.py::test_every_pair_of_route_policies \
  interop/python/tests/test_kit.py::{test_every_rule_has_a_level_for_every_role_and_a_way_to_show_it,test_a_broken_peer_fails_and_the_report_says_how,test_the_next_command_runs_that_one_check_again}
uv run --frozen --project interop/python python interop/python/pair_matrix.py --peer "$PEERDROP_CLI"
```

## Verdict

The local evidence supports these two transfers and the tested failure paths. Keep broader
compatibility and certification claims open.

## Not checked

The review followed the changed driver, consent, routing, host, directory and report paths.
It did not review every existing Rust module, assess cryptography, exercise physical mobile
or WAN conditions, or run foreign releases. No public binding, service or default changed.
