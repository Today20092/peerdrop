# Compatibility reports

For a small Rust and Python exchange in each direction, see [pair evidence](pairs.md).

See the [interoperability dashboard](dashboard.md) for the build and platform tested in each report,
or [search the implementation directory](directory.md) for role reports, measured pairs and capability status.

These reports show what three version 2 peers of this repository do when the [verification kit](../conformance.md#check-a-version-2-peer) tests them. [Version 2 is frozen at 2.0](../../versioning.md#the-protocol). Each report names the contract and commit it tested. Earlier reports describe drafts.

| Report | Peer |
| --- | --- |
| `peerdrop-cli` | The [`peerdrop` command](../../../crates/peerdrop-cli/README.md), which runs the Rust library |
| `peerdrop-py` | The [Python peer](../../../interop/python/README.md), written from the specification |
| `clean-room-sender`, `clean-room-receiver` | The [client that a fresh agent built](../../../interop/clean-room/README.md) from the documents. It claims the two smallest roles, so it has two reports. Nobody maintains it |

The [web page](../../../interop/web/README.md) has two **partial** Chromium reports.
All 12 selected [durable storage checks](browser-durable.json) and all 8 [download checks](browser-handed_off.json) passed.
Only the durable run covers recovery after a crash. Neither run establishes full browser conformance.
The selected checks are `BROWSER` in [compatibility.py](../../../interop/python/compatibility.py). The [browser tests](../../../interop/python/browser/test_browser.py) also check that a receiver with durable storage can pause and cancel a transfer.

In Chromium and Firefox, the test adapter removes delivery records from durable storage. The page must report an unknown outcome and ignore any remaining partial file. Downloads have no durable record to forget.

A separate browser test exercises the page's own cleanup. It copies and dates records in a temporary profile so the next delivery finds 550 records. The sender checks which deliveries the page remembers after applying the 30-day and 500-record limits. When the sender retries an expired delivery, the page requests every group again. The test checks the saved bytes.

A rule that a partial report did not observe is **incomplete** in a [comparison](#compare-a-change-with-its-base), never a pass.
The default command refreshes only the four native reports. Check the browser reports against the same contract before publishing.

For a release candidate, run the full Chromium matrix from a clean checkout. Choose a new output folder outside the checkout.

```sh
uv run --frozen --project interop/python python interop/python/compatibility.py --out ../candidate-reports --browser-full
```

This runs the native checks and both browser storage modes. It builds a separate page under `target/web-kit` with the `kit-vectors` feature. The browser loads that WebAssembly module to check public fixtures for links, address hints, fingerprints, routes, labels, manifest digests, token IDs and operation proofs. Normal builds omit the test export.

These checks run before a peer opens. The page still needs a relay to connect. An answer for a token fixture says nothing about issuing a token, checking a proof during a transfer or revoking access. Inspect each report for unsupported checks and manual requirements before making a support claim.

### Full browser run, 29 December 2026

The [final candidate](https://github.com/Today20092/peerdrop/commit/e8623c69f9483badda0ea9615fd3a1f80e115e1a) used draft contract `04add69337b1`. Chromium on Windows and Linux and Firefox on Linux gave the same results in each mode.

| Storage | Passed | Failed | Unsupported | Total |
| --- | ---: | ---: | ---: | ---: |
| Durable | 658 | 0 | 260 | 918 |
| Download handoff | 598 | 0 | 320 | 918 |

Both verdicts are incomplete. Ten rules have a manual check. Seven require manual checks alone. Three also have automated checks (`result.saved`, `result.no_names` and `link.policy`). A download hands the file to the browser and cannot confirm that it was saved. The published Chromium samples above use a smaller set so that pull requests can compare the same cases with the base branch.

### Full browser run, 27 December 2026

Every check, with the command above, on Windows with the page built from `0988041` and contract `3da505f2179d`:

| Browser and storage | Passed | Failed | Unsupported | Coverage |
| --- | ---: | ---: | ---: | --- |
| Chromium, durable | 654 | 0 | 258 | All 912 checks |
| Chromium, download | 594 | 0 | 318 | All 912 checks |

Both verdicts are incomplete, for the reasons below. The published browser reports hold the sample, so that a pull request can compare its own with them.

### Additional Windows runs, 18 December 2026

These runs used the page built from `38b1d57` with contract `f20cc9bb59d5` and a loopback relay. Keep the sampled reports above for comparison with the same cases on the base branch.

| Browser and storage | Passed | Failed | Unsupported | Coverage |
| --- | ---: | ---: | ---: | --- |
| Chromium, durable | 635 | 0 | 138 | All 773 checks, fresh run after a disk-full interruption |
| Chromium, download | 578 | 0 | 195 | All 773 checks |
| Firefox, durable | 89 | 0 | 0 | Eight transfer and storage checks plus 81 public vectors |
| Firefox, download | 8 | 0 | 0 | Eight transfer and storage checks |

Both Chromium verdicts are incomplete. Six mandatory rules require manual evidence for route enforcement before and during a transfer, progress rate, stranger handling and space reservation. The download run also lacks evidence for `control.told_hashing` and `recovery.saved_stays`.

For the Firefox sample, add `--firefox` to the browser adapter arguments. Select the `SOME` checks in `compatibility.py` for each storage mode. In durable mode also select `vector.link.*`, `vector.link_hints.*`, `vector.route.*` and `vector.fingerprint.*` with `--vectors`. The sample makes no claim about killing Firefox mid-transfer.

The first durable Chromium run ran out of disk after the kit retained hundreds of profiles. All 26 affected checks passed on retry. A fresh run produced the numbers above. The kit now releases each profile after recording the result. Its cleanup regression and an 88-case Chromium subset passed separately.

We made these reports ourselves, with our own kit. No outside party has checked them. The kit runs over loopback on one computer, so a report says nothing about real networks or other systems.

## Progress in the archived client

The original [build trial](../agent-build-trial.md) passed the checks available that day.
At `80127dc` we reproduced both failures in the reports below. The archived client accepts
a `progress` message with both `phase: waiting_consent` and `items`. [Section 6.6](../peerdrop-v2.md#66-progress-and-pause)
requires exactly one form. Both roles should close the connection with code 1.

The [correction](../../../interop/lite-progress/progress.patch) checks for exactly one non-null field.
Run these commands from the repository root. Each tests a temporary copy and leaves the original
client and its reports unchanged.

```sh
python3 interop/lite-progress/check.py
python3 interop/lite-progress/check.py --full
```

On macOS, the corrected copy passed both malformed-message checks. The full loopback run
passed 261 sender checks and 367 receiver checks with zero failures. Another 182 sender
and 270 receiver checks were unsupported. Manual checks still apply. This retest measures
the correction separately from the independent build trial.

On Windows, the current kit also asked the sender to preserve the
[`no_answer` decline](../peerdrop-v2.md#64-accept-and-decline). The archived sender reported
`internal`. The temporary correction now recognizes `no_answer` and still maps an
unknown reason to `internal`. On 26 December the full corrected run passed 262
sender and 367 receiver checks with no failures. It reported 182 and 270 unsupported,
respectively. The original trial code and its results remain unchanged.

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

## Make the reports again

A pull request that changes a protocol rule does not make these reports. It carries the new contract digest, matching vectors, and this page, `dashboard.md` and `badges/` made again from the old reports:

```sh
uv run --frozen --project interop/python python interop/python/compatibility.py --write-docs
```

An old report that passed then shows as `historical`. One that failed or is partial keeps that label, and the dashboard names the contract of each.

Refresh the reports in one regular pull request of their own. The `compatibility` job, which runs on a pull request that touches the protocol or has the label `full-ci`, also makes them for its base, a commit of main. Take a run whose base has the current rules, copy its `base` reports (the `head` ones name a merge commit that is not on main) and run:

```sh
gh run download RUN_ID -n compatibility -D ../ci-reports
cp ../ci-reports/base/*.json docs/protocol/compatibility/
uv run --frozen --project interop/python python interop/python/compatibility.py --check-reports
uv run --frozen --project interop/python python interop/python/compatibility.py --write-docs
```

`--check-reports` names every report made with another contract. A release tag runs it too, and publishes nothing while it fails.

You can also make the reports locally. You need [uv](https://docs.astral.sh/uv/), [Rust](https://rustup.rs) and a C compiler. From a clean checkout, run:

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

**Timing:** `scenario.a_sender_that_tells_nothing_new_gets_none` failed twice under load on 2026-12-15. The last data stream opens at 80 seconds, just as the receiver can finish closing. Both runners now allow a normal peer close at that step alone. They still require the exact `not_received` result and no saved file. The original failures did not record the close reason.

**Known:** `scenario.a_cut_manifest_goes_on_after_a_restart` failed for the command once on 2026-12-15, in the first run of `--out --browser` while other builds ran on the same computer. It passed alone. A comparison then raises an alert for it and for `manifest.pages`; run the check alone before you trust such an alert.

Each JSON file has the [format of the kit's report](../schema/conformance-report-v1.schema.json). Two things are different from what the kit prints. The time of each check is left out. A failed check does not repeat what the peer said, because that text can hold paths or ids, and `next_command` shows it to you.

## Compare a change with its base

Every ready pull request touching protocol code or docs (and any draft carrying `full-ci`) runs `compatibility-head` and `compatibility-base` side by side in [the check workflow](../../../.github/workflows/check.yml), then compares them in `compatibility`.
The two report jobs build the reports of the change and of the base revision in parallel, both with Chromium (reusing cached base reports for the same base commit when available, except for forks), and `compatibility` compares them with [compare.py](../../../interop/python/compare.py).
The job fails, which is the alert, when any of these happens:

- A rule or a check passed in the base, and in the change it does not pass. Missing, `unsupported`, `incomplete` and by hand are not passes.
- A rule or a check fails in the change and did not fail in the base, a new check included.
- A report of the base has none in the change, by its name and role.

The job's summary page lists, for each report, the commit, the contract digest and the verdict of both sides.
Then it lists the alerts, the missing reports, every changed rule and check, and the rules that only a person can check.
What got better is listed too, without an alert.
The artifact `compatibility` holds the same as JSON (`compatibility.json`) and both sides' reports. They hold no paths, addresses, tokens or peer ids.
If the base revision cannot make reports yet, the job compares the reports published in it, and warns. Each report still names its own commit.

To make a comparison yourself, from clean checkouts of the base and of the change:

```sh
uv run --frozen --project interop/python python interop/python/compatibility.py --out ../reports-base --browser   # in the base
uv run --frozen --project interop/python python interop/python/compatibility.py --out ../reports-change --browser # in the change
uv run --frozen --project interop/python python interop/python/compare.py ../reports-base ../reports-change --evidence evidence.json --summary summary.md
```

`--browser` builds the web page, which needs what [scripts/check.py](../../../scripts/check.py) needs for it. Leave it out to compare the native reports only; browser reports in the base folder then count as missing.
To compare a change with what is published, give `docs/protocol/compatibility` as the base folder. The exit code is 0 when nothing got worse, 1 for an alert and 2 when a report is not one.

<!-- The rest is made by interop/python/compatibility.py. -->

## Results

Kit 1.1.0, rules 2.0, contract `9958656d80fc`. Commit `912e0e21f1e4`, Linux 7.0.0-1024-azure, 2027-01-01.

| Report | Role | Verdict | Checks: pass | fail | unsupported | Rules: pass | fail | unsupported | by hand only |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| [peerdrop-cli](peerdrop-cli.json) | `agent-cli` | **pass** | 1156 | 0 | 0 | 97 | 0 | 0 | 11 |
| [peerdrop-py](peerdrop-py.json) | `full-peer` | **pass** | 1156 | 0 | 0 | 97 | 0 | 0 | 11 |
| [clean-room-sender](clean-room-sender.json) | `minimal-sender` | **fail** | 260 | 2 | 412 | 39 | 2 | 14 | 5 |
| [clean-room-receiver](clean-room-receiver.json) | `minimal-receiver` | **fail** | 368 | 1 | 542 | 55 | 1 | 22 | 10 |

### What peerdrop-cli did not show

Nothing, but for the rules below.

### What peerdrop-py did not show

Nothing, but for the rules below.

### What clean-room-sender did not show

| Rule | What it says | Level | Result | Checks passed | Why |
| --- | --- | --- | --- | --- | --- |
| `control.malformed` | A malformed message is not answered, and the connection closes with code 1 | mandatory | **fail** | 41 of 42 | `malformed.initiator.progress_with_both_forms` |
| `experiment.relay_list` | With x-relay-list, an entry counts only if its body and signature have their forms, its times hold at this moment and the signature of its key verifies over the exact bytes; a copy is refused whole when it is too large or of another version; and a merge gives the same list for any order of the copies. Checked only of a peer whose describe lists the experiment | optional | **unsupported** | 0 of 99 | the peer does not implement x-relay-list |
| `experiment.hold` | With x-peerdrop-hold, a statement counts only if its body and signature have their forms and the peer that the reader expects signed it under the right label, with both peers taking the same signatures; a permission names its holder or says any, and covers one sender, one size and at most 90 days; and only a result for exactly this held file counts: saved and declined end the send, withdrawn ends only this placement. A sender stores only a permission that the peer at the other end signed for it, and never one that was taken back. A holder reserves room only under such a permission, after its app said yes, within its own totals and the free room of its disk, and gives the same reply to the same request. It checks the sender’s proof against the reservation, envelope, file length and digest. Checked only of a peer whose describe lists the experiment | optional | **unsupported** | 0 of 228 | the peer does not implement x-peerdrop-hold |
| `answer.decline_heard` | The sender tells its user the reason of a decline, and an unknown one as internal | mandatory | **fail** | 3 of 4 | `scenario.a_decline_no_answer` |

It has no support for these optional capabilities, so their rules were not checked:

- `multi_transfer`: `session.persistent`
- `paged_manifest`: `manifest.digest`, `manifest.pages`
- `pause`: `pause.items`
- `fetch`: `fetch.asks`, `fetch.fail_closed`, `fetch.delivery`
- `bao_ranges`: `ranges.bao`, `ranges.payload`
- `token`: `token.form`, `token.proof`, `token.storage`

### What clean-room-receiver did not show

| Rule | What it says | Level | Result | Checks passed | Why |
| --- | --- | --- | --- | --- | --- |
| `control.malformed` | A malformed message is not answered, and the connection closes with code 1 | mandatory | **fail** | 47 of 48 | `malformed.acceptor.progress_with_both_forms` |
| `experiment.not_negotiated` | A peer that implements x-exec-mode, x-symlink or x-text-intent reads its fields and its item kind as malformed when that capability is not negotiated. Checked only of a peer whose describe lists the experiment: one without it ignores them by the core rules | optional | **unsupported** | 0 of 3 | the peer does not implement x-exec-mode; the peer does not implement x-symlink; the peer does not implement x-text-intent |
| `experiment.preview` | With x-preview, a picture is sent or shown only if its header passes: JPEG, PNG or WebP by its first bytes, at most 40,960 bytes, 8,192 pixels a side, 4,194,304 pixels and one frame. SVG, HTML and everything else are refused. Checked only of a peer whose describe lists the experiment | optional | **unsupported** | 0 of 39 | the peer does not implement x-preview |
| `experiment.text_intent` | With x-text-intent, a saved text gets a button only for a known code, the media type text/plain, a size of 1 to 65,536 bytes that is the size offered, and UTF-8 without a zero byte; a link also only as an https address of at most 2,048 bytes with a plain name and path. Every other file is saved without one. Checked only of a peer whose describe lists the experiment | optional | **unsupported** | 0 of 38 | the peer does not implement x-text-intent |
| `experiment.relay_list` | With x-relay-list, an entry counts only if its body and signature have their forms, its times hold at this moment and the signature of its key verifies over the exact bytes; a copy is refused whole when it is too large or of another version; and a merge gives the same list for any order of the copies. Checked only of a peer whose describe lists the experiment | optional | **unsupported** | 0 of 99 | the peer does not implement x-relay-list |
| `experiment.hold` | With x-peerdrop-hold, a statement counts only if its body and signature have their forms and the peer that the reader expects signed it under the right label, with both peers taking the same signatures; a permission names its holder or says any, and covers one sender, one size and at most 90 days; and only a result for exactly this held file counts: saved and declined end the send, withdrawn ends only this placement. A sender stores only a permission that the peer at the other end signed for it, and never one that was taken back. A holder reserves room only under such a permission, after its app said yes, within its own totals and the free room of its disk, and gives the same reply to the same request. It checks the sender’s proof against the reservation, envelope, file length and digest. Checked only of a peer whose describe lists the experiment | optional | **unsupported** | 0 of 228 | the peer does not implement x-peerdrop-hold |

It has no support for these optional capabilities, so their rules were not checked:

- `multi_transfer`: `session.unique_transfers`, `session.persistent`
- `paged_manifest`: `manifest.digest`, `manifest.pages`
- `pause`: `pause.items`
- `fetch`: `fetch.asks`, `fetch.fail_closed`, `fetch.delivery`
- `bao_ranges`: `ranges.bao`, `ranges.payload`
- `token`: `token.form`, `token.proof`, `token.limits`, `token.storage`
- `delivery`: `recovery.remembers`, `delivery.one_at_a_time`, `delivery.check`

### What only a person can check

The kit cannot check these rules, or only a part of them. **No report here says that a person did.** [What an agent found](hand-checks.md) stands apart.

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
| `delivery.reuse` | Have peer A send a file, then peer B send the same file to the same path, and a third send after the person changed the saved file. Both later ones must ask for every range. The wire cannot show where a copy came from | by hand | by hand | – | by hand |
| `link.policy` | Capture the traffic for a link with r, a and h hints | rest by hand | rest by hand | rest by hand | rest by hand |
| `nearby.advertise` | Browse for `_peerdrop._udp.local.` and read its TXT record. `scripts/nearby-check.sh` finds `peerdrop` by it on a network without internet | rest by hand | rest by hand | – | rest by hand |
