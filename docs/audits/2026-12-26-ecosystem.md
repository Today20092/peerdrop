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
| 3, 12 | `e600b05` | [Truncation and cancelled setup](../../interop/python/tests/test_binding_driver.py) |
| 4, 7 | `84fc076` | [Application events](../../interop/python/tests/test_app_contract.py) and [compatibility profiles](../../interop/python/tests/test_profiles.py) |
| 5–6 | `79328ab` | [Agent trials](../../interop/python/tests/test_agent_trial_results.py) and [transfer comparisons](../../interop/python/tests/test_transfer_comparison.py) |
| 8, 13 | `098e4b2` | [Local child receipts](../../interop/python/tests/test_sidecar.py) and runner cleanup |
| 9 | `26f4f36` | Both documentation tests in the [Rust CLI](../../crates/peerdrop-cli/src/main.rs) |
| 10 | `b3f8df4` | [Independent build scoring](../../interop/python/tests/test_agent_trial_results.py) |
| 11 | `75a3a84` | [Recovery evidence](../../interop/python/tests/test_registry.py) |

## Where to continue

| Tickets | What the evidence covers | Where the evidence ends |
| --- | --- | --- |
| #173, #176 | [Compatibility profiles](../protocol/conformance/profiles.md) and the [host contract](../bindings/application.md) describe both directions. | A shared candidate still requires an authenticated connection, consent and a result. |
| #174, #175 | [Two kit drivers](../protocol/conformance/driver.md) and [two live transfers](../protocol/compatibility/pairs.md). | The simulation covers a subset. Rust engine changes, release comparisons and device jobs remain open. |
| #165, #166, #177 | [LAN streams](../protocol/extensions/direct-lan-study.md), [browser policy](../protocol/extensions/standalone-browser-study.md) and [route selection](../../interop/python/tests/test_route_selection.py). | The transport studies and simulation make no claim of deployed support. |
| #167, #185 | [First transfer](../protocol/minimal-v2.md) and a [child process](../bindings/stdio.md) handling one generated file. | More languages, general file access and durable sidecar restart still need work. |
| #171, #172, #183 | [Text and preview checks](../../interop/python/tests/test_v2_preview.py), [external protocol examples](../protocol/compatibility/bridges.md) and a [local directory](../protocol/compatibility/directory.md). | New media behavior, real upstream pairs and public certification remain open. |
| #188, #189, #192 | [Review index](../protocol/pairing-review-index.md), [simulated deadlines](../../interop/python/tests/test_v2_deadlines.py) and [current consent](../../interop/python/tests/test_v2_pair_consent.py). | Outside review and physical slow links are separate. Pairing grants no new permission. |
| #190, #191 | [Offline scoring](../benchmarks/trials.md) with synthetic inputs. | No benchmark winner or live agent success rate. |
| #193, #194 | [Offline delivery today](../protocol/offline-delivery-baseline.md) and [proposed rendezvous outcomes](../protocol/extensions/rendezvous-cases.md). | Neither authorizes a service. |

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

10. **An agent could use an existing peer and still get independent credit.** `scripts/trial_report.py:108–122` at `0c67e94`
    - **Role.** An independent implementation trial measures whether the published instructions are enough.
    - **Problem.** A successful sample still counted as clean after adding the source, CLI or SDK to its references.
    - **Fix.** Keep the trial in the total and flag implementation access. Allow the published verification kit.
    - **Impact.** A working implementation could hide a missing rule in the documentation.

11. **The directory accepted contradictory recovery results.** `interop/python/registry.py:55–68` at `0c67e94`
    - **Role.** Two tests show what survives a crash.
    - **Problem.** The synthetic review still verified a role after changing the recovery summary to say a passing crash test had failed.
    - **Fix.** Use the kit's own calculation to check the summary against the two results. Mark disagreements incomplete.
    - **Impact.** A reader could see a verified role alongside an incorrect account of recovery.

## Should fix

12. **Cancelled setup leaves an endpoint open.** `interop/python/peerdrop_kit/script.py:97–116`
   - **Role.** Relay setup opens an endpoint before waiting for it to be online.
   - **Problem.** Cancelling the online wait happens before the endpoint enters the runner's cleanup list. A cancelled test recorded zero calls to close.
   - **Fix.** Close the endpoint on a failed wait and exercise cancellation with a local double.
   - **Impact.** Subsequent jobs in the same process may inherit a still-open endpoint.

13. **One cleanup error skipped the other endpoint.** `interop/python/peerdrop_kit/script.py:695–698` at `aee9891`
   - **Role.** The runner owns the temporary endpoints used for the scripted side of each test.
   - **Problem.** A simulated peer that raised during shutdown closed only its own endpoint.
   - **Fix.** Register every endpoint's close operation before stopping the peer.
   - **Impact.** A failing test can leave resources open for the next test.

## Verification

The Linux run used `75a3a8451bd6a1b5f6d0d0f67bf5473fa5b1c498`. The
[recorded exchange](2026-12-26-pair.json) identifies the actual executable by BLAKE3.
Its original source revision was unknown. Each direction delivered one generated 4 KiB file
over loopback. Both receivers' bytes matched and both senders saw a saved receipt. Both
hellos negotiated seven features. The sample uses a single push and does not exercise each
feature. The [directory](../protocol/compatibility/directory.md) remains separate.

The [Windows pair report](2026-12-26-pair-windows.json) pins both source revisions to
`75a3a84`. It passed in both directions with the same contract, roles, negotiated features,
byte checks and receipts. These are two local runs, each between programs on one computer.
Run the [pair command](../protocol/compatibility/pairs.md) from a clean build to repeat them.

| Program | Version | Role | Storage | Tested | Revision | Contract | Reported | Manual | Assessment |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| peerdrop-cli | 0.1.0 | agent-cli | durable | 2026-12-20 | ad485443f853 | d6b2613b49a0 | pass | 12 | historical |
| peerdrop-py | 0.1.0 | full-peer | durable | 2026-12-20 | ad485443f853 | d6b2613b49a0 | pass | 12 | historical |
| clean-room-sender | 0.1.0 | minimal-sender | durable | 2026-12-20 | ad485443f853 | d6b2613b49a0 | fail | 5 | failed |
| clean-room-receiver | 0.1.0 | minimal-receiver | durable | 2026-12-20 | ad485443f853 | d6b2613b49a0 | fail | 10 | failed |
| browser-durable | 0.1.0 | browser-peer | durable | 2026-12-20 | ad485443f853 | d6b2613b49a0 | partial | unknown | partial |
| browser-handed_off | 0.1.0 | browser-peer | handed_off | 2026-12-20 | ad485443f853 | d6b2613b49a0 | partial | unknown | partial |

The table is a snapshot of the archived reports. A current trial cannot make old reports current.
The [comparison tool](../../interop/python/compare.py) found no regression across 19 selected
scenarios on `51ea4c9` and `75a3a84`. The Python peer passed all 19 on both. The same older
Linux CLI passed 18 on both. It reported `internal` for `scenario.a_decline_no_answer` instead
of `no_answer`. Its timestamp predates [the change](https://github.com/Today20092/peerdrop/pull/126).
The CLI built from `c3c3ecc` on Windows passed that case. All these runs cover a subset.
With only the two new Linux reports, the directory showed one failed role, one partial
role and four unknown entries. It assigned no pair or bridge result.

In a fresh exported checkout the
[sender tutorial](../protocol/minimal-v2.md) produced exit codes 0, 1 and 0. The middle run used
the deliberate wrong trailer. The contract digest remained
`bf3eaaf441d26b04acb02ffe02d359ac8e7130b061d10f04ef8190ef61f56fb9`.

The [host tests](../bindings/application.md#reproduce-the-host-decisions) canceled an unanswered
offer and reported a save when a late cancellation crossed the commit. After a lost receipt or
a killed sender, a new process checked the same delivery and repeated the request without a
duplicate. The [stdio host](../bindings/stdio.md) produced `saved`, `declined` and `cancelled`
for the three decisions. In the [offline timeline](../protocol/offline-delivery-baseline.md),
`test_a_fetch_after_a_crash` and `test_the_sender_may_ask` both passed. They exercise recipient
restart and a delivery check while the peers can communicate.

The [route simulation](../../interop/python/tests/test_route_selection.py) covered all 16 policy
pairs. At tick 0 the local-only run discarded a stale session and rejected two forbidden routes
before lookup. It started an allowed attempt at 0, rejected a different identity at 2, and made
one offer at 4 after cancelling the stalled attempt. The tunnel example only used a simulated
availability flag. Reachability on a real tunnel remains open in [#116](https://github.com/Today20092/peerdrop/issues/116).

On Windows 11, `python scripts/check.py` at `79328ab` ran 530 Rust tests. Only the two in
finding 9 failed. Both passed at `26f4f36`. At `dc10459` the desktop built the CLI, ran 41 host,
pair and directory tests successfully, transferred in both directions and passed
`pnpm --dir site check`. At `c3c3ecc` the full check exited 0 with 530 Rust tests,
2,197 Python tests, 9 script tests and 88 live checks passing. One Rust test and five Python
tests were skipped. The 21 stdio tests passed separately with the newly built CLI.

At `75a3a84`, `python scripts/check.py` on Windows exited 1. Python passed 2,202 tests and
skipped five platform or browser cases. All 88 live checks passed. The only failure was
the [nearby test](../../crates/peerdrop/tests/nearby.rs#L247), which counted 191 of 192
connections. It passed four repeats and the entire Rust step passed on rerun, with 530
passed and one skipped. The cause of the first failure is unconfirmed. No assertion,
timeout or Rust implementation was changed.

```sh
cargo nextest run --locked -p peerdrop --test nearby --stress-count 4
cargo nextest run --locked --workspace --no-fail-fast -E "not (binary(=v2_busy))"
```

The standard browser step could not find the full Chromium install. The Windows browser
suite ran separately with `PEERDROP_WEB` and `PEERDROP_WEB_TOOL` set to the build outputs.
Across the Chromium headless shell, Firefox and WebKit, 55 tests passed. WebKit supplied
no storage for this page, so nine tests skipped. In a separate Linux export
of `75a3a84`, all three checks in [test_web_page.py](../../interop/python/tests/test_web_page.py)
passed with Chrome for Testing headless shell 159.0.8154.6. The temporary copy changed browser
discovery and the executable path only. This run covered the link page. Browser transfers
require separate tests.

### Combined changes

After [#195](https://github.com/Today20092/peerdrop/pull/195),
[#196](https://github.com/Today20092/peerdrop/pull/196) and
[#197](https://github.com/Today20092/peerdrop/pull/197) merged, Git combined `75a3a84`
with `cd5b5ac` without conflicts. The exported tree `688b3ce96811b32eff6ed1556dc415275db72b66`
indexed all 68 Markdown pages. All 262 tests in the 16 Python test modules changed since
`51ea4c9` passed in that export, with the Linux CLI and Cargo offline. These include the
package layout checks. They do not build a new Rust executable.

## Repeat the focused checks

From the root in Bash with uv and a built CLI, set `PEERDROP_CLI` to the executable. At
the tested revision the following run passed **350** cases. It includes every changed Python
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

Two other Linux runs at `75a3a84` checked the existing conversation fixtures and reports.
The counts overlap with the focused run. The first covers 99 v1 and 320 v2 conversations
plus two controls for replaying a reset. The second includes the five new cases for
findings 10 and 11. All five failed before the corrections.

```sh
# 421 passed
uv run --frozen --project interop/python pytest -q interop/python/tests/test_conversations.py
# 76 passed
uv run --frozen --project interop/python pytest -q interop/python/tests/test_{agent_trial_results,registry,compare,kit}.py
```

### Compare the same scenarios

Run the following in each checkout with `out` set to a different empty directory outside
the repository. Set `PEERDROP_CLI` and `vectors` to absolute paths to the Rust command and
its `kit_vectors` example. These scenarios do not use the vector helper. If it is unavailable,
omit the final `"$vectors"` argument.
Use the same programs for both revisions to isolate the effect of changing the kit.
Keep the reports even if a kit command exits 1. Inspect failures on each revision separately.

```sh
# Use the same CLI and its vector helper with each checkout.
cases=(
  a_file_is_sent a_file_arrives a_decline_user_declined a_decline_no_answer
  a_declined_hello received_is_not_called_saved a_cancel_that_crosses_the_accept
  a_cancel_that_came_too_late a_sender_cancels a_receiver_cancels a_cancel_after_the_results
  a_visible_peer_answers_a_probe a_probe_after_the_hello stream_a_wrong_trailer
  stream_one_byte_short stream_one_byte_after_the_trailer only_the_lost_item_is_sent_again
  a_saved_file_is_proved_without_its_bytes transfers_run_side_by_side
)
only=()
for c in "${cases[@]}"; do only+=(--only "scenario.$c"); done
kit=(uv run --frozen --project interop/python python interop/python/kit.py --jobs 1)
"${kit[@]}" --role full-peer "${only[@]}" --report "$out/python.json" -- python interop/python/adapters/python_peer.py
"${kit[@]}" --role agent-cli "${only[@]}" --report "$out/rust.json" -- python interop/python/adapters/peerdrop_cli.py "$PEERDROP_CLI" "$vectors"
```

Set `base` and `head` to those two directories and `results` to a third empty directory.
An unchanged failure still needs its own explanation.

```sh
uv run --frozen --project interop/python python interop/python/compare.py "$base" "$head" \
  --evidence "$results/evidence.json" --summary "$results/summary.md"
```

## Verdict

The local evidence supports these two transfers and the tested failure paths. Keep broader
compatibility and certification claims open.

## Not checked

The review followed the changed driver, consent, routing, host, directory and report paths.
It did not review every existing Rust module, assess cryptography, exercise physical mobile
or WAN conditions, or run foreign releases. No public binding, service or default changed.
