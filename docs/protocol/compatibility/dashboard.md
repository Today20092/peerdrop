# PeerDrop interoperability dashboard

Current contract `1b620c88a7484d161fb81a1731751d67a828ad25971898da62e317d47753685e`. Each label covers one build and role or pair.
Read the [assessment rules](directory.md) or [try an example](../minimal-v2.md).
A saved result means the peer committed the file. A handoff cannot confirm a final save.

## Libraries

[Where to get each package and how it was tested](../../bindings/packages.md).

| Library | Tested on | Sides | Storage | Limits |
| --- | --- | --- | --- | --- |
| [peerdrop (Rust crate)](../../../crates/peerdrop/examples/swap.rs) 0.3.2 | Linux, Windows, macOS | initiator and acceptor | durable, or what the app's own destination says | Mobile apps need their own binding |
| [peerdrop-web (WebAssembly)](../../../interop/web/README.md) 0.1.0 | Chromium | initiator and acceptor | durable or handed_off | Needs a relay. Firefox was sampled. Safari is untested |
| [peerdrop-py (Python wheel)](../../../interop/python/examples/packed_pair.py) 0.1.0 | Linux, Windows, macOS | initiator and acceptor | durable | Reference peer, no stable API |
| [peerdrop-local (Node.js and Bun)](../../../interop/node/swap.mjs) 0.3.2 | Linux, Windows, macOS | initiator | durable | Starts the installed command. Sends, fetches and checks, no inbox |

## Role reports

### peerdrop-cli 0.3.2

[`historical`](peerdrop-cli.json) · agent-cli · initiator and acceptor · durable

- Tested 2026-12-31 on Windows with iroh. The kit reported `pass`.
- Build `dd78e3a7231e`, kit 1.1.0, contract `737f4b97255a`.
- Today20092/peerdrop · MIT OR Apache-2.0
- Limits: No role report from macOS.
- Manual checks (12): route.fail_closed, route.before_dialling, route.no_relayed_bytes, progress.rate, result.saved, result.no_names, token.storage, receive.remote_strangers, receive.reserve, receive.contained, receive.quarantine, link.policy.

### peerdrop-py 0.1.0

[`historical`](peerdrop-py.json) · full-peer · initiator and acceptor · durable

- Tested 2026-12-31 on Windows with iroh. The kit reported `pass`.
- Build `dd78e3a7231e`, kit 1.1.0, contract `737f4b97255a`.
- Today20092/peerdrop · MIT OR Apache-2.0
- Limits: Reference peer. Asks for ranges only up to 4 MiB.
- Manual checks (12): route.fail_closed, route.before_dialling, route.no_relayed_bytes, progress.rate, result.saved, result.no_names, token.storage, receive.remote_strangers, receive.reserve, receive.contained, receive.quarantine, link.policy.

### clean-room-sender 0.1.0

[`failed`](clean-room-sender.json) · minimal-sender · initiator · durable

- Tested 2026-12-31 on Windows with iroh. The kit reported `fail`.
- Build `dd78e3a7231e`, kit 1.1.0, contract `737f4b97255a`.
- Unmaintained trial · MIT OR Apache-2.0
- Limits: Failed checks. A trial, not for use.
- Manual checks (5): route.fail_closed, route.before_dialling, route.no_relayed_bytes, progress.rate, link.policy.

### clean-room-receiver 0.1.0

[`failed`](clean-room-receiver.json) · minimal-receiver · acceptor · durable

- Tested 2026-12-31 on Windows with iroh. The kit reported `fail`.
- Build `dd78e3a7231e`, kit 1.1.0, contract `737f4b97255a`.
- Unmaintained trial · MIT OR Apache-2.0
- Limits: Failed checks. A trial, not for use.
- Manual checks (10): route.fail_closed, route.before_dialling, route.no_relayed_bytes, progress.rate, result.saved, result.no_names, receive.remote_strangers, receive.reserve, receive.contained, receive.quarantine.

### browser-durable 0.1.0

[`partial`](browser-durable.json) · browser-peer · initiator and acceptor · durable

- Tested 2026-12-31 on Windows with iroh. The kit reported `partial`.
- Build `dd78e3a7231e`, kit 1.1.0, contract `737f4b97255a`.
- Today20092/peerdrop · MIT OR Apache-2.0
- Limits: Needs a relay. Private browser storage, which the browser may delete.
- Manual coverage unknown.

### browser-handed_off 0.1.0

[`partial`](browser-handed_off.json) · browser-peer · initiator and acceptor · handed_off

- Tested 2026-12-31 on Windows with iroh. The kit reported `partial`.
- Build `dd78e3a7231e`, kit 1.1.0, contract `737f4b97255a`.
- Today20092/peerdrop · MIT OR Apache-2.0
- Limits: Needs a relay. A download cannot confirm a final save.
- Manual coverage unknown.

## Rust CLI and Python pair history

### Linux · a082b6d8ea8f

Report [a082b6d8ea8f](../../audits/2026-12-26-pair.json) · `historical`

Matrix 1, Linux, iroh, loopback, durable. Tested unknown. Kit 1.1.0, contract bf3eaaf441d2.

- python unknown, 7937cab4a39b at 75a3a8451bd6
- rust unknown, 452527b6ab32 at unknown

| Case | Sender to receiver | Result | Negotiated |
| --- | --- | --- | --- |
| file | full-peer to agent-cli | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |
| file | agent-cli to full-peer | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |


### Windows · ccaa37e9b7ee

Report [ccaa37e9b7ee](../../audits/2026-12-26-pair-windows.json) · `historical`

Matrix 1, Windows, iroh, loopback, durable. Tested unknown. Kit 1.1.0, contract bf3eaaf441d2.

- python unknown, 7937cab4a39b at 75a3a8451bd6
- rust unknown, 3142e64cc49b at 75a3a8451bd6

| Case | Sender to receiver | Result | Negotiated |
| --- | --- | --- | --- |
| file | full-peer to agent-cli | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |
| file | agent-cli to full-peer | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |


### Windows · 8c9a02caa76e

Report [8c9a02caa76e](pairs/2026-12-27-v0.1.0-windows.json) · `historical`

Matrix 2, Windows, iroh, loopback, durable. Tested 2026-12-27. Kit 1.1.0, contract dd5a0b98c39d.

- python 0.1.0, 073c88c5a383 at bc49ff9365bf
- rust 0.1.0, aa77538d3f31 at 8023a1654687

| Case | Sender to receiver | Result | Negotiated |
| --- | --- | --- | --- |
| file | full-peer to agent-cli | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |
| file | agent-cli to full-peer | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |
| refuse | full-peer to agent-cli | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |
| refuse | agent-cli to full-peer | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |
| cancel | agent-cli to full-peer | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |
| folder | agent-cli to full-peer | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |

Outside this run

- browser-durable (untested)
- browser-handed_off (untested)
- previous-to-current (untested)
- independent-minimal (unsupported-by-runner)
- android-ios (hardware-unavailable)
- upstream-apps (untested)
- network-change (manual-required)
- interrupted-write (untested)
- restart (untested)
- lost-receipt (untested)


### Windows · 1903e711bb49

Report [1903e711bb49](pairs/2026-12-27-windows.json) · `historical`

Matrix 2, Windows, iroh, loopback, durable. Tested 2026-12-27. Kit 1.1.0, contract dd5a0b98c39d.

- python 0.1.0, 073c88c5a383 at bc49ff9365bf
- rust 0.1.0, c6972bb689fd at bc49ff9365bf

| Case | Sender to receiver | Result | Negotiated |
| --- | --- | --- | --- |
| file | full-peer to agent-cli | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |
| file | agent-cli to full-peer | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |
| refuse | full-peer to agent-cli | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |
| refuse | agent-cli to full-peer | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |
| cancel | agent-cli to full-peer | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |
| folder | agent-cli to full-peer | pass | bao_ranges, delivery, fetch, multi_transfer, paged_manifest, pause, token |

Outside this run

- browser-durable (untested)
- browser-handed_off (untested)
- previous-to-current (untested)
- independent-minimal (unsupported-by-runner)
- android-ios (hardware-unavailable)
- upstream-apps (untested)
- network-change (manual-required)
- interrupted-write (untested)
- restart (untested)
- lost-receipt (untested)

## App interface and local program upgrades

Read the [draft support rules and trial notes](local-programs.md). Unsupported, skipped and failed cases stay separate.

### peerdrop-app/1 (draft) · linux-x86_64 · 1512713ed833

Report [1512713ed833](trials/local-programs-2027-01-01.json) · `draft-self-reported`

Tested 2027-01-01 over loopback with wire `/peerdrop/2`, contract `1642fcb394c6`, app `interop/local/app.py` (`654ea948afb7`). Pass: 27, unsupported: 5, skipped: 1, fail: 0.

- oldest: `peerdrop` 0.3.0 (`df1e00b1f16a`)
- previous: `peerdrop` 0.3.1 (`fb944c893abb`)
- current: `peerdrop` 0.3.2 (`7797afdff1e9`)

| Case | Direction | Programs | Interface | Adapter | Wire | Status | Outcome |
| --- | --- | --- | --- | --- | --- | --- | --- |
| oldest-accept | oldest-to-oldest | 0.3.0 -> 0.3.0 | peerdrop-app/1 | native | /peerdrop/2 | pass | saved |
| oldest-decline | oldest-to-oldest | 0.3.0 -> 0.3.0 | peerdrop-app/1 | native | /peerdrop/2 | pass | declined |
| oldest-cancel | oldest-to-oldest | 0.3.0 -> 0.3.0 | peerdrop-app/1 | native | /peerdrop/2 | pass | cancelled |
| previous-accept | previous-to-previous | 0.3.1 -> 0.3.1 | peerdrop-app/1 | native | /peerdrop/2 | pass | saved |
| previous-decline | previous-to-previous | 0.3.1 -> 0.3.1 | peerdrop-app/1 | native | /peerdrop/2 | pass | declined |
| previous-cancel | previous-to-previous | 0.3.1 -> 0.3.1 | peerdrop-app/1 | native | /peerdrop/2 | pass | cancelled |
| current-accept | current-to-current | 0.3.2 -> 0.3.2 | peerdrop-app/1 | native | /peerdrop/2 | pass | saved |
| current-decline | current-to-current | 0.3.2 -> 0.3.2 | peerdrop-app/1 | native | /peerdrop/2 | pass | declined |
| current-cancel | current-to-current | 0.3.2 -> 0.3.2 | peerdrop-app/1 | native | /peerdrop/2 | pass | cancelled |
| oldest-to-previous-lose | oldest-to-previous | 0.3.0 -> 0.3.1 | peerdrop-app/1 | native | /peerdrop/2 | pass | saved |
| oldest-to-current-lose | oldest-to-current | 0.3.0 -> 0.3.2 | peerdrop-app/1 | native | /peerdrop/2 | pass | saved |
| previous-to-oldest-lose | previous-to-oldest | 0.3.1 -> 0.3.0 | peerdrop-app/1 | native | /peerdrop/2 | pass | saved |
| previous-to-current-lose | previous-to-current | 0.3.1 -> 0.3.2 | peerdrop-app/1 | native | /peerdrop/2 | pass | saved |
| current-to-oldest-lose | current-to-oldest | 0.3.2 -> 0.3.0 | peerdrop-app/1 | native | /peerdrop/2 | pass | saved |
| current-to-previous-lose | current-to-previous | 0.3.2 -> 0.3.1 | peerdrop-app/1 | native | /peerdrop/2 | pass | saved |
| newer-app-on-oldest | newer-app-to-oldest | 0.3.0 -> 0.3.0 | peerdrop-app/1 | native | /peerdrop/2 | unsupported | refused_before_offer |
| newer-app-on-previous | newer-app-to-previous | 0.3.1 -> 0.3.1 | peerdrop-app/1 | native | /peerdrop/2 | unsupported | refused_before_offer |
| incompatible-app-major | incompatible-major-to-current | 0.3.2 -> 0.3.2 | peerdrop-app/2 | native | /peerdrop/2 | unsupported | refused_before_offer |
| incompatible-cli-v | incompatible-cli-v-to-current | 0.3.2 -> 0.3.2 | peerdrop-app/1 | native | /peerdrop/2 | unsupported | refused_before_offer |
| installed-localsend-oldest-to-previous | oldest-to-previous | 0.3.0 -> 0.3.1 | peerdrop-app/1 | trial-1->trial-2 | /peerdrop/2 | pass | acknowledged |
| installed-localsend-oldest-to-current | oldest-to-current | 0.3.0 -> 0.3.2 | peerdrop-app/1 | trial-1->trial-2 | /peerdrop/2 | pass | acknowledged |
| installed-localsend-previous-to-oldest | previous-to-oldest | 0.3.1 -> 0.3.0 | peerdrop-app/1 | trial-1->trial-2 | /peerdrop/2 | pass | acknowledged |
| installed-localsend-previous-to-current | previous-to-current | 0.3.1 -> 0.3.2 | peerdrop-app/1 | trial-1->trial-2 | /peerdrop/2 | pass | acknowledged |
| installed-localsend-current-to-oldest | current-to-oldest | 0.3.2 -> 0.3.0 | peerdrop-app/1 | trial-1->trial-2 | /peerdrop/2 | pass | acknowledged |
| installed-localsend-current-to-previous | current-to-previous | 0.3.2 -> 0.3.1 | peerdrop-app/1 | trial-1->trial-2 | /peerdrop/2 | pass | acknowledged |
| installed-sendme-oldest-to-previous | oldest-to-previous | 0.3.0 -> 0.3.1 | peerdrop-app/1 | trial-1->trial-2 | /peerdrop/2 | pass | received |
| installed-sendme-oldest-to-current | oldest-to-current | 0.3.0 -> 0.3.2 | peerdrop-app/1 | trial-1->trial-2 | /peerdrop/2 | pass | received |
| installed-sendme-previous-to-oldest | previous-to-oldest | 0.3.1 -> 0.3.0 | peerdrop-app/1 | trial-1->trial-2 | /peerdrop/2 | pass | received |
| installed-sendme-previous-to-current | previous-to-current | 0.3.1 -> 0.3.2 | peerdrop-app/1 | trial-1->trial-2 | /peerdrop/2 | pass | received |
| installed-sendme-current-to-oldest | current-to-oldest | 0.3.2 -> 0.3.0 | peerdrop-app/1 | trial-1->trial-2 | /peerdrop/2 | pass | received |
| installed-sendme-current-to-previous | current-to-previous | 0.3.2 -> 0.3.1 | peerdrop-app/1 | trial-1->trial-2 | /peerdrop/2 | pass | received |
| posix-fd-passing-windows-and-browsers | host-to-helper | 0.3.2 -> 0.3.2 | peerdrop-app/1 | trial-1 | none | unsupported | unsupported_platform |
| stable-app-major | host-to-program | 0.3.0 -> 0.3.2 | peerdrop-app/1 | native | /peerdrop/2 | skipped | awaiting_owner_stability_decision |

## External targets

- [localsend 1.19.1](bridges/targets.json) (localsend-v2.2, loopback-only)
- [sendme 0.37.3](bridges/targets.json) (iroh-blobs-0.103.1, loopback-only)

## Capabilities and experiments

Check the [reserved names](../fixtures/experiments-v2.json) before choosing an app name.
That list also covers message types and fields.

| Name | Status | Scope |
| --- | --- | --- |
| [multi_transfer](../peerdrop-v2.md#43-capabilities) | stable | Required by full |
| [pause](../peerdrop-v2.md#43-capabilities) | stable | Required by full |
| [bao_ranges](../peerdrop-v2.md#43-capabilities) | stable | Required by full |
| [paged_manifest](../peerdrop-v2.md#43-capabilities) | stable | Required by full |
| [token](../peerdrop-v2.md#43-capabilities) | stable | Required by full |
| [fetch](../peerdrop-v2.md#43-capabilities) | stable | Required by full |
| [delivery](../peerdrop-v2.md#43-capabilities) | stable | Required by full |
| [x-short-code](../../extensions.md#where-the-experiments-are-now) | experimental | security review pending |
| [x-pake-pair](../../extensions.md#where-the-experiments-are-now) | experimental | security review pending |
| [x-exec-mode](../../extensions.md#where-the-experiments-are-now) | experimental | Unix only |
| [x-symlink](../../extensions.md#where-the-experiments-are-now) | experimental | Unix only |
| [x-preview](../../extensions.md#where-the-experiments-are-now) | experimental | pictures up to 40 KiB, needs fetch |
| [x-compress-zstd](../../extensions.md#where-the-experiments-are-now) | experimental | requires zstd |
| [x-relay-list](../../extensions.md#where-the-experiments-are-now) | experimental | security review pending |
| [x-rendezvous](../../extensions.md#where-the-experiments-are-now) | experimental | no client in the command, security review pending |
| [x-peerdrop-hold](../../extensions.md#where-the-experiments-are-now) | experimental | through encrypted hand-off, pickup pending, security review pending |
| [x-small-batch](../../extensions.md#where-the-experiments-are-now) | experimental | field measurements pending |
| [x-text-intent](../../extensions.md#where-the-experiments-are-now) | experimental | a hint for apps, no switch in the command |
| [x-content-reuse](../../extensions.md#where-the-experiments-are-now) | experimental | draft, needs bao_ranges |
| [x-striped](../../extensions.md#where-the-experiments-are-now) | experimental | draft |
| [x-webrtc](../../extensions.md#where-the-experiments-are-now) | experimental | draft |
