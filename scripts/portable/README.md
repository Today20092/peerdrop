# PeerDrop portable test

Use the same receiver package on any supported machine of its platform and
architecture. A new device does not need a new build. These are unsigned
test packages. No SSH, administrator account or background service is needed.

## On the receiving computer

1. Connect Tailscale. Extract the entire package into its own folder.
2. Windows x64: open **PeerDrop Receiver.exe**. On Intel or Apple silicon
   Macs, open **Start.command**. On Linux x64 or arm64, run
   `./"PeerDrop Receiver"` from the extracted folder.
3. Check the detected address against Tailscale. Enter the operator's
   Tailscale IPv4 address or accept the suggested one if it matches.
4. Choose a test. Confirm the data budget and press Enter to start.
5. Tell the operator your address and test number when the window says
   **Ready**. Leave it open. Press Ctrl+C to cancel.

| Choice | Payload before overhead | Test | Sender option |
| --- | ---: | --- | --- |
| 1 Quick (default) | 1 MiB | One file | `--quick` |
| 2 Standard | 101 MiB | 1 MiB then 100 MiB | none |
| 3 Extended | 2,134 MiB | Five pairs at each size, 1 GiB and pause/retry | `--base PATH` |

Allow at least 2 GiB free on the temporary drive for Extended. Each file
has a fresh single-use grant. The receiver verifies its name and SHA-256
before deleting the test data. A session ends after the final file or
30 minutes. Forced termination can leave PeerDrop-test-* folders in the
temporary directory. Delete the extracted folder to remove the receiver.

If the OS blocks the test, record the message. Do not disable firewall or
signature protection. The receiver changes no firewall settings. The
control listener binds to one Tailscale IPv4 address on TCP 42734 and
accepts only the selected operator address. The CLI also needs direct UDP.
Tailscale carries the private control exchange. A direct PeerDrop connection
can still travel over a VPN or through a Tailscale relay. Never share a grant.

## On Android

Use the separate Android arm64 test APK (Android 9 or later). Select the
phone's Tailscale address, check the operator address, tap **Start test**
and keep the app in the foreground. Choose Quick on the sender. The APK
supports only that one test. Uninstall after testing.

## On the sending computer

From the PeerDrop repository with Python 3.12+, curl and a packaged CLI,
substitute the receiver's address and local CLI paths. Use a new report
filename for each attempt. The sender can start first and wait five minutes.

```sh
python3 scripts/portable_send.py "$RECEIVER" /path/to/peerdrop --quick --wait-ready 300 --out quick.json
python3 scripts/portable_send.py "$RECEIVER" /path/to/peerdrop --out standard.json
python3 scripts/portable_send.py "$RECEIVER" /path/to/candidate --base /path/to/base --out extended.json
```

Each command needs a fresh receiver session. On the Dell, prefix with
`dell-job run`. Allow two GiB of scratch space in the sender's working
directory. In a cellular trial, check the data allowance before testing.

- If the test cannot reach the receiver, check both Tailscale addresses and
  the selected sender. A used session or a different plan stops before any
  transfer. Restart the receiver to change plans.
- If the report says `no_route`, the control port was reachable but the
  sender could not reach the data endpoint. Keep that report, note the
  network and restart the receiver for a fresh attempt.
- Compare only complete runs. The timer includes CLI launch through receipt.
  The independent receiver check follows timing. Extended alternates which
  build goes first in each pair. The last file requires a real partial
  resume. Different final address classes invalidate a speed comparison.
  Address classes alone cannot prove the physical network route.

## Build and verify

From the repo root, supply a trusted release archive with its adjacent
.sha256 file. The packaging script uses Go and Python 3.12+. It infers
the target from the release package. Omitting --sender leaves the address
blank. Set it to the operator's Tailscale IPv4 to offer a default.

```sh
python3 scripts/portable_pack.py --out dist/receivers dist/peerdrop-*.zip dist/peerdrop-*.tar.gz
go test scripts/portable/main.go scripts/portable/main_test.go
SUITE=quick scripts/portable/smoke.sh /path/to/native/peerdrop
scripts/portable/smoke.sh /path/to/native/peerdrop
SUITE=extended scripts/portable/smoke.sh /path/to/candidate /path/to/base
```

Use only the glob patterns that match your archives. The smoke scripts use
a local loopback control listener and never contact the selected operator.
