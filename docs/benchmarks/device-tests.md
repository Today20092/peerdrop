# Testing on another device

Start with the [guest kit](../../scripts/guest/README.md) for an account-free
Quick, Standard or Extended check. Use the [private kit](../../scripts/portable/README.md)
for paired baseline comparisons on Tailscale. No remote
desktop or SSH access is needed. Get permission and agree on the data budget.
Keep the sender and receiver powered and note both operating systems, build
revisions and network conditions. Use synthetic data only.

## Guest tests without a VPN

Open [PeerDrop Check](https://peerdrop-check.ayoub-abedrabbo.workers.dev/)
to join a Quick test or download an unsigned desktop kit. With Node and
npm installed, this starts the menu on a supported desktop.

```sh
npx https://peerdrop-check.ayoub-abedrabbo.workers.dev/check.tgz
```

The command loads a package from the test site. It does not require an
npm account. Use the full URL, since the short registry name has not
been published by this project.

Run **Self** on one computer to check the packaged programs. For different
networks, select **Host** and privately send the resulting invitation file
to one guest. They select **Join**. Count a pass only when the host confirms
the checksum. Start a fresh session to swap roles or networks. Only the
invitation is private. The unsigned kit is reusable. Avoid putting the
invitation inside the kit, an issue, a URL or a log.

With Node and the downloaded multi-platform package, run the following
from its folder. This opens the same menu as the standalone kit.

```sh
npx --offline --yes ./peerdrop-check-0.1.0.tgz
```

For automation, append `self`, `host` or `join /path/to/PeerDrop.invite`.
For the larger suites use `host standard` and `join standard FILE`, or
replace `standard` on both sides with `extended`. Standard checks 101 MiB.
Extended checks 1,391 MiB including a partial resume. These invitations
permit multiple transfers up to the suite budget. Keep them private.
Use the verified tarball until the registry version and integrity match.
To rebuild with all platforms, supply all five trusted CLI archives with
their adjacent checksums to the packer. A single input builds a package
for only that target, as in each package CI job.

```sh
python3 scripts/guest_pack.py --release dist/peerdrop-*.zip dist/peerdrop-*.tar.gz
python3 scripts/guest_verify.py dist/guest/PeerDrop-Check-linux-x64.tar.gz --online
npm publish --dry-run --ignore-scripts --access public ./dist/guest/peerdrop-check-0.1.0.tgz
```

The optional online check runs two processes on one machine with public
discovery enabled. It cannot establish performance across networks. The
final direct path may include an existing VPN.

### Hosting without an npm account

Build the browser folder as described below. Add the five verified desktop
archives to a fresh build with the command below. Use the exact destination
origin for the package dependencies. This step creates a public download
page and packages in the build directory. It never uploads them.

```sh
python3 scripts/guest_site.py target/guest-web dist/guest https://example.org
```

Only deploy that directory. Check the static file list and the Worker name
with a Cloudflare CLI dry run before publishing. The hosted command is
`npx https://example.org/check.tgz` with the same origin substituted. npm
resolves the platform packages as optional HTTPS dependencies. The launcher
checks the selected executable against its SHA-256 before running it. No
install script is involved. npm may download more than one platform package.
The hosted standalone tar archives have normalized ownership metadata. Use
the checksum beside the actual download.

### Phones and tablets

The check workflow assembles the `guest-web` artifact from the existing
PeerDrop browser engine. To assemble locally after the browser build, run
`python3 scripts/guest_web.py target/web target/guest-web`. Serve only the
resulting folder on a dedicated HTTPS origin with WebAssembly and module
worker support, without third-party scripts. Keep the `_headers` file.
No deployment is automatic. For a live relay check with an extracted native
host, run the following command with the browser dependencies installed.

```sh
uv run --frozen --project interop/python python interop/python/browser/guest_check.py target/guest-web --host "/path/to/PeerDrop Check"
```

Add `--live https://example.org` to check a deployed copy. The test compares
the site assets against the staged files before using a fresh invitation.
Mobile emulation does not replace a physical Android or iOS test.

On a phone, open that site, select the trusted invitation and send the test.
The browser downloads the sample and engine, then sends the sample through
a relay. Compare the receipt with the host's verification. This checks
PeerDrop over a relay. It cannot measure native direct throughput.

## Private receiver tests and HTTPS controls

| Receiver | First run | Next run |
| --- | --- | --- |
| Windows x64 | Quick, 1 MiB | Standard then Extended |
| Linux x64 or arm64 | Quick | Standard then Extended, record open-file limit |
| macOS Intel or Apple silicon | Quick | Standard then Extended, record firewall prompts |
| [Android arm64](../../scripts/android/portable/README.md) | Quick on Wi-Fi | Fresh Quick on cellular |
| iPhone, iPad or any modern browser | [HTTPS control](../../scripts/edge-test/README.md) when hosted | Native PeerDrop remains untested |

For each desktop route, run the same candidate with a fixed receiver. Use
the matching sender for the first two tests. For Extended, add a reference
sender and allow 2,134 MiB plus overhead. To reverse direction use the
other machine's CLI and a compatible receiver package on the original sender.
The mobile app is receive-only. The browser control uses HTTPS to Cloudflare
and does not count as PeerDrop evidence.

## Run order

1. Check the private control path and verify a 1 MiB receive. For the Android
   test keep the activity visible. Start the operator's command with
   `--wait-ready 300` before switching apps on the phone.
2. Test a larger file on an unmetered route. Use the same test number on
   each side. Do not count a transfer unless the recipient verifies it.
3. Repeat Extended on each eligible desktop network. Retain failed attempts
   in separate reports. Repeat a noisy or slower comparison on an idle
   machine. A pause/retry result does not prove recovery after process death.
4. For separate recovery tests use the [Android fault trial](../../scripts/android/README.md)
   and [large interrupted file procedure](recovery.md#large-interrupted-file).
   Test concurrent devices separately from single-peer speed comparisons.
5. For folder loads, run the [10,000-file comparison](transfer.md) and
   [metadata benchmarks](paging.md). Use the [QUIC experiments](windows.md)
   for simulated delay and loss. Keep public WAN and forced relay results
   separate from Tailscale results.

Use one output JSON per run. Preserve the count, stage, reason and checksum
evidence. Record network changes and user interruptions alongside it. Never
include grant files, peer addresses or unfiltered command output. Compare
against the [release thresholds](release-verification.md). A successful
test on one machine cannot establish support for every OS or device.

## Guest verification on 2026-12-18

The public guest launcher had SHA-256
`77825efb598ac491165cc5bb2bf6fe29a3805a74d0df524965e716d6ce5918c7`.
The native CLI artifacts came from [package run 50377094312](https://github.com/Today20092/peerdrop/actions/runs/50377094312).
Its source tree matched the merged revision `d2a5f78` used for the browser engine.

The hosted command started on Windows x64 and Linux x64. Windows sent
Standard (101 MiB) and Extended (1,391 MiB) to Linux. The sender confirmed
all seven receipts. The receiver independently verified all seven SHA-256
checks. The 1 GiB transfer took 27.267 seconds including startup. The final
256 MiB transfer resumed with 8,912,864 bytes retained. The reported final
paths were direct. Both machines were in the same household with Tailscale
available. SSH carried the private invitations for this automated trial.
The result does not establish public WAN throughput or prove an interface.

The live page sent the Quick sample through a relay from Chromium emulating
a mobile viewport. The native host verified its SHA-256.

A physical Android phone also passed Quick over cellular data, as confirmed
by the tester. Taildrop delivered the invitation. The Linux host verified
the 1 MiB sample by SHA-256. This trial established connectivity and file
integrity. The host did not record the browser, route or transfer speed.
iOS, macOS and Linux arm64 still need verification.
