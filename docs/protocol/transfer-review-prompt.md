# Reviewing PeerDrop transfers

Copy the prompt below for work on this checkout. It works with local tests
alone. Add other test devices only when the person responsible for them
has authorized their use for this run. This document grants no access.

## Prompt

> I maintain PeerDrop. Improve end-to-end file transfers in this repository
> for apps and AI agents on Windows, macOS, Linux, Android, iOS and the
> web. Use generated files, temporary workspaces and local test peers.
> Keep my personal files, PeerDrop profile and credentials out of tests,
> prompts and reports.
>
> Measure connection setup, time to first byte, completion time, transferred
> bytes and retry cost. Pick a measured bottleneck, implement a fix and
> compare the same workloads before and after. Include both compressible
> and already compressed or random data. Report regressions and the limits
> of each result. Test 100× to 1,000× goals on named workloads. Distinguish
> fewer bytes, faster local operations and faster end-to-end transfers.
>
> Review the changed code for file integrity, consent, access limits and
> safe retry behavior. Verify these properties with local regression tests.
> Preserve authentication, encryption, route restrictions, version 1
> compatibility and stable command output. Keep experimental features
> opt-in. Make it easy for an agent to decide when to stop or retry.
>
> Run the relevant checks for Rust, Python and the browser, then run
> `python scripts/check.py`. Report the exact platforms, routes and
> versions tested. Label each route as direct or relayed. Distinguish
> device runs, emulators and build-only checks.
> Remove the temporary files and processes you created.

## Optional additions

**Two-device test.** Supply the names of the two approved machines for
this run and the connection to use. For example, “I authorize a direct
transfer of generated test files between my development PC and my wired
test laptop on my LAN. Use only their existing connection. If either
endpoint is unavailable, finish the local tests and record the gap.”
See the [two-device benchmark](../benchmarks/transfer-performance.md#reproduce-on-two-devices).

**Android.** “Use my named emulator for a temporary round trip in both
directions. Verify the saved bytes, remove the test app and restore the
emulator to its starting state.” Specify the emulator in the request.

**Additional review.** “Use $hydra. Ask model:antigravity/gemini-4-neon
to review the performance changes. Give reviewers the same scope and
only the source and aggregate measurements needed for their assignment.”

## Resume after an interruption

> Continue the PeerDrop review in this checkout. Inspect the diff and
> completed checks first. Keep existing work and reuse verified results.
> Continue with the next unfinished check. Use only the test devices and
> data authorized in this request. If a step is blocked, report the step
> and continue independent local checks.

Include the base revision, the last completed check and any remaining
device scope. Leave out private paths, device addresses, raw logs and
links containing tokens. A [security review record](../audits/2026-12-18-transfer-paths.md)
and the [measured results](../benchmarks/transfer-performance.md) show
what to record.
