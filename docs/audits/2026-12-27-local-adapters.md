# Review of extension names, upgrades and installed helpers

**What this repo does** — PeerDrop transfers files between applications. The draft
host in this review runs one approved local helper per request. I assumed one
user, one upload or at most two fetch slots, each limited to 64 KiB, and the
generated inputs in the [local trials](../protocol/compatibility/local-programs.md).
The [earlier review](2026-12-26-interop-studies.md) covers the native peer fixes
and the first compatibility studies.

## Must fix

1. **A private extension could take a name the specification already uses.** [Rust name check](https://github.com/Today20092/peerdrop/blob/2b0ae026136c9da827d20fb7344673a9d886f9cf/crates/peerdrop/src/v2/capability.rs#L53-L86)
   - **What** — An application chooses an extension name before advertising it.
   - **Problem** — Nine names were missing, including `x-striped` and `x-webrtc`.
   - **Fix** — [#210](https://github.com/Today20092/peerdrop/pull/210) aligns the 22 reservations. The contract tests detect a deleted active or retired name.
   - **If skipped** — Two implementations can use one name for incompatible data.

2. **A damaged delivery record could lead to a second prompt.** [Replay engine](../../interop/local/engine.py#L25-L47)
   - **What** — A new or older reader opens a delivery after a lost reply.
   - **Problem** — Removing the original intent left an existing receipt and allowed a second attempt. Comparing decoded objects also accepted a boolean in place of format number 1.
   - **Fix** — Require the exact recorded inputs and receipt for a positive check. Keep any surviving state and refuse a new offer in that home.
   - **If skipped** — The example can report a different delivery as complete or ask twice.

3. **An unfamiliar reason could allow a positive result.** [Editor](../../interop/local/app.py#L40-L58)
   - **What** — The app reads a terminal event from another version.
   - **Problem** — A new reason next to a familiar success was ignored.
   - **Fix** — Accept only the known state and reason combinations. Unknown obligations, recovery actions and outcomes stop with `unconfirmed`.
   - **If skipped** — An older integration could present a result it does not understand as a successful delivery.

4. **A closed standard input could consume the upload handle.** [Host](https://github.com/Today20092/peerdrop/blob/13dbada2fd8f01f4e3ca1457e7cdf918f4625ccf/interop/local/adapter.py#L118-L154)
   - **What** — A launcher can release file descriptor 0 before the host opens an upload.
   - **Problem** — Starting the helper replaced that descriptor with the request pipe.
   - **Fix** — Move item handles above descriptors 0 through 2. Run the example with standard input closed.
   - **If skipped** — An otherwise valid helper reads the wrong stream and the transfer fails.

5. **Cancellation had two gaps.** [Process exit](https://github.com/Today20092/peerdrop/blob/13dbada2fd8f01f4e3ca1457e7cdf918f4625ccf/interop/local/adapter.py#L81-L119) and [dispatch](https://github.com/Today20092/peerdrop/blob/13dbada2fd8f01f4e3ca1457e7cdf918f4625ccf/interop/local/adapter.py#L171-L199)
   - **What** — The host controls the time limit for each job.
   - **Problem** — A zero time limit could still launch a helper. A stop that arrived during the last wait returned `acknowledged` after the output pipe closed.
   - **Fix** — Check before launch. Bound each wait and check again at exit. The two regression cases return `cancelled` before launch and `unconfirmed` after dispatch.
   - **If skipped** — A cancelled request can still start, or its caller can publish a late result.

6. **Mixing trial data with published reports broke the comparison check.** [Report loader](../../interop/python/compare.py#L19-L29)
   - **What** — The kit validates every JSON file directly in the report directory.
   - **Problem** — A draft application trial there failed validation and no comparison evidence was written. CI and a local run both reproduced this.
   - **Fix** — Move [the record](../protocol/compatibility/trials/local-programs-v1.json) into a subdirectory. Leave the report validator intact.
   - **If skipped** — The release comparison fails before it can report actual differences.

7. **A matching path could pass for a received file.** [Wormhole reader](../../interop/studies/wormhole_helper.py#L138-L176)
   - **What** — The test checks the receiver's actual output.
   - **Problem** — A local link to the expected bytes and a ZIP entry marked as a link both passed the initial reader.
   - **Fix** — Check the file type without following links and check entry type, name, size and bytes. Read only the two known members. Both failing examples now pass by rejecting the fixture.
   - **If skipped** — A test could claim the recipient has a regular file when no such file was transferred.

## Verification

The [host tests](../../interop/python/tests/test_local_trials.py) exercise the
replay and process boundaries. The [Wormhole tests](../../interop/python/tests/test_wormhole_study.py)
check both directions, the recorded failures and the generated archives offline.

```sh
uv run --frozen --project interop/python pytest -q -W error interop/python/tests/{test_compare,test_local_trials,test_wormhole_study}.py
```

See [the live Wormhole recipe](../protocol/compatibility/wormhole.md#reproduce)
and [the CLI and helper recipe](../protocol/compatibility/local-programs.md#reproduce).
The [standalone upload example](../bindings/local-adapters.md#make-a-package-outside-the-checkout)
also returned `acknowledged` with just the documented test script, manifest,
upload helper and host in a fresh directory. The process had the Python
standard library and loopback, with no checkout or installed PeerDrop package.
The [reservation change](https://github.com/Today20092/peerdrop/pull/210)
has its own cross-language checks and is independent of the helper trials.

### Follow-up checks for the earlier studies

- [Slow transfer](../protocol/routerless-handoff.md#measure-one-file-on-real-clocks).
  Count time between actual writes. A long setup, a repeated counter or waiting
  after the last byte cannot turn a short transfer into a ten-minute result.
  Test a premature end and a silent source separately.
- [Ordinary text](../protocol/extensions/text-and-previews.md#ordinary-files-across-two-implementations).
  Four cases initially failed because a minimal Python receiver never enters
  the persistent session callback. The test now observes the negotiated
  capabilities on the control stream. All eight cases pass without enabling
  a text action.
- [Consent](../protocol/extensions/receive-grants.md#what-an-existing-push-token-can-do).
  Check every test inbox, including partial files. A second delivery gets
  `busy` while the first holds the last allowance. Reopen the receiver to
  check what it actually charged and where it saved the file.
- [Service choice](../protocol/extensions/rendezvous-review.md#when-each-side-chooses-a-different-policy).
  Count contacts as well as outcomes for every pair of policies. A blocked
  lookup must leave no call on the fake mailbox. A busy database and a
  committed reservation both deny a competing writer.

**Verdict** — All seven findings have fixes and regression checks in the proposed changes.
Keep the new helper interface experimental.

**Not checked** — Production installation or isolation, mobile and Windows handles,
arbitrary archive extraction, real user permissions, public services and three
released host versions. These studies do not authorize replacing Waft's adapter.
