# What this repo does

PeerDrop sends files between programs. Each program checks what arrived and what the receiver saved.
This [#164](https://github.com/Today20092/peerdrop/issues/164) review assumes two local peers, one job per child process,
up to 250,000 items in an offer, and one developer building packages and reports.

## Results on 27 December 2026

The review found 15 problems. All 15 have fixes. Line numbers refer to the review before fixes at `b2f09730`.
The [first review](2026-12-26-ecosystem.md) covers the earlier work.

| Findings | Where to repeat the check |
| --- | --- |
| 1, 5, 6 | [Browser transfers](../../interop/python/browser/test_browser.py) with real local peers |
| 2 to 5 | [Child process, stops, timeouts and receipts](../../interop/python/tests/test_sidecar.py) |
| 7, 13 | [Python messages](../../interop/python/tests/test_v2_fixtures.py) and [six readers](../../interop/python/tests/test_lexical.py) |
| 8, 14, 15 | [Isolated installs and live exchanges](../bindings/packages.md) |
| 9 to 11, 15 | [Build identity](../../interop/python/tests/test_pair_matrix.py), [directory](../../interop/python/tests/test_registry.py) and [pair reports](../protocol/compatibility/pairs.md) |
| 12 | [Content reuse measurements](../benchmarks/content-reuse.md) |

## Must fix

1. **The browser hid the size of a partial selection** (`interop/web/peer/page.js:81-111,190-199`)
   - **What this is.** The page shows 200 names at a time.
   - **Problem.** With 401 files, **Receive** took the first 200. The result omitted the other 201.
   - **Fix.** Show the count before consent. Update it when the person checks a box or opens another page. Count skipped files afterward.
   - **If we skip it.** A person can spend a single-use invitation on fewer files than intended.

2. **A retry could miss a stop** (`interop/python/sidecar_cli.py:283-297`)
   - **What this is.** A host can ask the command to pause or cancel a job.
   - **Problem.** A stop just after `running` could see the previous attempt's idle record. The host discarded that result.
   - **Fix.** Repeat that specific stop while the retry starts, within the existing 12-second limit. Read the transfer's final result.
   - **If we skip it.** The command can deliver a file after a person pressed cancel.

3. **An expired question could break shutdown** (`interop/python/sidecar_cli.py:253-260,272-327`)
   - **What this is.** The host has 45 seconds to finish a job.
   - **Problem.** A timeout marked a pending answer as complete. The command reported uncertainty, then rejected a matching late reply.
   - **Fix.** Report `no_answer`. Discard one matching late reply without acting on it.
   - **If we skip it.** The app can lose the result of an offer nobody accepted.

4. **The host accepted impossible receipts** (`interop/python/sidecar_host.py:107-114`)
   - **What this is.** A receipt tells the host what the transfer did.
   - **Problem.** A receive job could report `arrived` before consent. A send could report `saved` before it started running.
   - **Fix.** Check which operation can produce each result. Require the preceding events.
   - **If we skip it.** A broken child can make the host show success.

5. **A timeout looked like a refusal** (`interop/web/peer/page.js:200-209,318`, `interop/python/sidecar_cli.py:74-100`)
   - **What this is.** The browser and child translate the command or protocol reason.
   - **Problem.** No answer, a full disk, a size limit and a busy peer all looked like personal refusals.
   - **Fix.** Show the specific reason. Reserve the child's `declined` result for a person's decision.
   - **If we skip it.** A person may request another link when the disk is full.

6. **An interrupted transfer gave the wrong next step** (`interop/web/peer/page.js:190-199,422-436`)
   - **What this is.** The page can receive a push or request a share.
   - **Problem.** Both paths told the person to try a link again. A receiver of a push has no such link.
   - **Fix.** Ask the sender to restart a push. For a fetch, let the person request the list again and review it.
   - **If we skip it.** A person can lose the only way to continue from a scanned invitation.

7. **Invalid JSON passed through ignored fields** (`interop/python/peerdrop_py/v2/frames.py:52-59`)
   - **What this is.** Python reads the message before it selects the fields it understands.
   - **Problem.** Python accepted `NaN`, `Infinity` and `-Infinity` in an extra field.
   - **Fix.** Reject all three during parsing. Keep ignoring valid extra fields.
   - **If we skip it.** Two readers can disagree about whether the same message is JSON.

8. **A crash could pass the package check** (`interop/python/examples/packed_pair.py:64-71`)
   - **What this is.** The test gives the program the wrong kind of link.
   - **Problem.** Any failure with empty output counted as correct rejection.
   - **Fix.** Require an explicit `link_damaged` result and the expected exit code. Test both directions in Rust, Node.js and Bun.
   - **If we skip it.** A broken package can appear to work.

9. **A local edit appeared to come from a commit** (`interop/python/pair_matrix.py:433-455`)
   - **What this is.** A pair report identifies both programs by their content and source revision.
   - **Problem.** The runner always credited the last commit, even after an edit. Its Python digest omitted the word list and dependency inputs.
   - **Fix.** Hash the inputs together. Leave the Python revision empty if they have local edits.
   - **If we skip it.** A reviewer can check out that revision and run a different program.

10. **Future results earned credit** (`interop/python/registry.py:110-116,150-170`)
    - **What this is.** A directory entry reports the date of a run.
    - **Problem.** A report dated 27 December could earn a badge on 26 December.
    - **Fix.** Use the UTC date for both roles and pairs. Mark future results as unknown.
    - **If we skip it.** A clock error can give credit before a run could have happened.

11. **A change to the kit hid older results** (`interop/python/pair_matrix.py:280-300`, `interop/python/registry.py:163-170`)
    - **What this is.** The directory keeps results for earlier versions.
    - **Problem.** Changing the kit version made a complete old record lose its build details.
    - **Fix.** Keep recognized earlier reports in history. Require the current kit and coverage for comparisons and new claims.
    - **If we skip it.** An upgrade can hide evidence of a regression.

12. **Six benchmark rates were missing** (`docs/benchmarks/content-reuse.md:95-107`)
    - **What this is.** Useful throughput divides the resulting file size by the median transfer time.
    - **Problem.** All six rates read `NaN`, which means the calculation produced no number.
    - **Fix.** Check the six medians against the raw rounds. Divide the measured byte counts by 1,048,576 and by seconds.
    - **If we skip it.** A reader cannot compare throughput from the table.

## Should fix

13. **One repeated name made large messages slow** (`interop/python/peerdrop_py/v2/frames.py:39-45`)
    - **What this is.** The reader remembers which fields appeared twice.
    - **Problem.** It scanned every name again for each name. An isolated 12,000-name parser check took 2.2 seconds.
    - **Fix.** Count names once when duplicates exist. The same local diagnostic took 13 milliseconds. This is a parser measurement.
    - **If we skip it.** Other transfers on the same event loop can wait for the scan.

14. **A missing program wasted the build** (`scripts/sdk_package.py:198-206,234-256`)
    - **What this is.** The package check builds isolated programs before it saves the archives.
    - **Problem.** Missing Bun or an existing output folder caused a late failure.
    - **Fix.** Check the requested tools, executable and output folder before Cargo runs.
    - **If we skip it.** The developer may have to repeat all builds and transfers.

15. **Two guides misstated the evidence** (`docs/protocol/compatibility/pairs.md:32`, `docs/bindings/packages.md:52-71`)
    - **What this is.** The guides tell the reader what has been checked.
    - **Problem.** One called a recorded revision unknown. The other left the manual step for live JavaScript transfers unclear.
    - **Fix.** Use the revisions in the linked reports. Name the separate command that runs the live transfers.
    - **If we skip it.** A reader may miss an upgrade check or discard a reproducible result.

## During final verification

Five further checks exposed problems after the first audit.

- The [kit](../../interop/python/kit.py) expected a download to say `received` at completion and `saved` on a later query.
  Now it expects `received` both times. All three receipt scenarios passed with durable storage.
  Two passed with downloads. The third needs a receipt after a browser restart, which downloads cannot supply.
- The [agent prompt](../../site/src/pages/agents.astro) made a 320-pixel page two pixels too wide.
  Long words can now wrap. The page and five guides fit at 320, 360, 390, 768 and 1,280 pixels.
- A shared build directory supplied an older command. The package check caught a send with
  the wrong link. A direct test with a missing source returned `nothing_to_send` on that build
  and `link_damaged` on the isolated build. We reran both [pair reports](../protocol/compatibility/pairs.md).
  The runner now [discards the report](../../interop/python/tests/test_pair_matrix.py) if the
  command's digest changes between cases.
- One cancellation run failed while the kit read a delivered file on Windows. It saw the name
  before it could open the file. Ten isolated attempts and the next full receiver run passed
  that case. The [kit](../../interop/python/peerdrop_kit/script.py) now retries an inaccessible
  or disappearing file within the existing deadline. A [persistent read error](../../interop/python/tests/test_kit.py)
  still fails the check, even when the expected inbox is empty.
- Regenerating the dashboard on Windows gave it two headings on the site and a blank title
  in the Markdown export. The [docs reader](../../site/src/lib/repo-docs.ts) now normalizes
  Windows line endings before it extracts the title. Both outputs show the same single heading.

## Integrating the latest trials

The [directory](../protocol/compatibility/directory.md) now uses the evidence from each
[external trial](../protocol/compatibility/bridges/targets.json). Both applications have
loopback evidence. The old test expected both to stay unmeasured.

Eleven new entry points failed the [help check](../../interop/python/tests/test_help.py)
when the trial scripts and agent commands met on the same branch. The fixes from
[#213](https://github.com/Today20092/peerdrop/pull/213) explain how to run the examples
before importing optional dependencies, reading a job or starting work.
Four examples also missed `--help` after another argument. For example, asking about
a sample path could run the trial. The checks now include this form without installed packages.
The Linux trials still require the [isolated runner](../../interop/studies/isolated.sh).

## Which work this verifies

- [Start a transfer](../protocol/minimal-v2.md), [review a browser share](../../interop/web/README.md)
  or [drive the local command](../bindings/stdio.md). The [package checks](../bindings/packages.md)
  ran in clean consumers. Two builds of the Rust crate, Python wheel and JavaScript tarball
  produced identical bytes for each package on Windows.
- The [transport tests](../protocol/conformance/driver.md) exercise stream ordering and backpressure.
  [Routes](../../crates/peerdrop/tests/routes.rs), [recovery](../../crates/peerdrop/tests/v2_recovery.rs)
  and [storage](../../crates/peerdrop/tests/v2_storage_contract.rs) cover changes during a transfer.
  [Content reuse](../benchmarks/content-reuse.md) measures generated files on loopback.
- The [dashboard](../protocol/compatibility/dashboard.md) keeps the independent trial results separate
  from the new [build comparisons](../protocol/compatibility/pairs.md). After the inbox fix,
  all six Windows reports retained the passes from `45191ca` with no new failures.
  Repeating the comparison after the extension name rules changed at `c5be982`
  also produced zero alerts. The [external trials](../protocol/compatibility/bridges.md)
  cover loopback on one host.
  Both Rust and Python passed 881 checks.
  The browser passed the 12 durable and eight download checks in the focused comparison.
  The archived peer failed the same three checks on both revisions. A separate
  [corrected copy](../../interop/lite-progress/check.py) passed 262 sender and 367 receiver
  checks. Another 182 and 270, respectively, were unsupported.

To reproduce the comparison, run the [compatibility script](../protocol/compatibility/README.md)
with `--browser --out` and a separate output directory in each clean checkout. Compare the
two directories with [compare.py](../../interop/python/compare.py).

## Verdict

Keep the fixes and the regression checks. Keep compatibility claims specific to the builds, roles and storage modes tested.

## Not checked

The review followed the changed paths and their callers. It did not cover every unchanged module, cryptography,
physical phones, radio links, wide-area network changes or independent certification. The tests used generated files
and local peers. No release, registry submission or public service is part of this work.

> 🤖 Written by GPT-6.3 Astra (AI) on behalf of Today20092.
