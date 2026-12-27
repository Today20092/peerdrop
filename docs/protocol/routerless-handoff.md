# Sending without a router

[Field plan for #170](https://github.com/Today20092/peerdrop/issues/170). The goal is a transfer
between two devices on a temporary Wi-Fi network with no internet. Today the user sets up
the network. An app can use a [v2 link](peerdrop-v2.md#101-links) with the recipient's
identity and a direct address even when multicast is blocked. This requires a working path
between devices. It says nothing about a Bluetooth file transport.

## A single, supervised offer

1. **Choose who hosts.** Use an isolated test device. If allowed, start a temporary protected
   hotspot with a new credential. Disable outside connectivity for the trial and verify this on
   both devices. Otherwise use an existing isolated LAN or report that offline hosting is
   unavailable. Never change a remote worker's network to try this.
2. **Join with permission.** Show who will join and which network will change. Share the
   Wi-Fi credential privately through the operating system. Keep it separate from the PeerDrop
   invitation. Cancel on denial, connection failure or an unexpected network. Joining grants
   no access to files.
3. **Open a short receive window** with a fresh test inbox and a separate temporary PeerDrop
   home on each device. For a CLI receiver use `peerdrop serve --inbox ./in --once --timeout 2m --route-policy local_only`.
   This makes the receiver visible to other local devices. Close it on exit. Only use this
   profile with a peer that can enforce [local policy](local-only-platforms.md).
4. **Show an invitation** from the receiver's token-free `ready` event. The receiving app can
   render the [short QR payload](peerdrop-v2.md#links-in-a-qr-code) with push mode, full peer
   ID and current local IP/port. Discard relay, public and DNS hints first. If it cannot fit,
   transfer the full local invitation privately as a file. An address entered by hand needs
   a separately verified full peer ID. A name, address or old contact alone is insufficient.
   Compare with the other screen and require the transport to prove that identity.
5. **Send a generated file.** For the CLI, import the invitation into a private file, then use
   `peerdrop send ./sample.bin --to ./invite --protocol 2 --route-policy local_only --attempts 1`.
   Both peers must set the policy. A link does not convey that setting. The weaker `--local`
   switch alone is insufficient. A fresh unpaired send may use a new identity. Never treat
   the sender's persistent `peerdrop id` or a device label as approval of that offer.
6. **Review and answer.** Check the intended sender, file names, bytes and destination. Use
   `peerdrop approve QUESTION` or `peerdrop decline QUESTION` with the current question from
   `peerdrop pending`. Stop for a human if unattended. Compare the received bytes with the
   generated source and check the final item status. An offered, transmitted or unconfirmed
   item cannot be counted as saved.
7. **Stop and clean up.** Allow cancellation during every step. While sending, use
   `peerdrop cancel ID` in the sender's home. Keep completed items. Stop discovery and the
   listener, discard invitations and temporary credentials, close the hotspot reservation or
   remove the temporary network profile, then restore the prior Wi-Fi. Rotate credentials
   for each trial. A link without a token has no built-in expiry. Closing the listener ends
   this receive window. Unpairing does not revoke a separately issued token.

## Who can do what

These are setup options to investigate. No physical pairing below has been verified here.

| Platform | Host or join plan | Refusal and fallback |
| --- | --- | --- |
| Android | Try the [local-only hotspot](https://developer.android.com/develop/connectivity/wifi/localonlyhotspot) or join in Settings. Its network has no internet. A hotspot can be shared by multiple apps. | Check the target API permission, including nearby Wi-Fi devices for apps targeting 33+. On refusal use a shared LAN or stop. Release only this app's reservation. |
| iOS / iPadOS | Prefer joining an existing network. With [joinOnce](https://developer.apple.com/documentation/networkextension/nehotspotconfiguration/joinonce), keep the app foregrounded. | [Personal Hotspot](https://support.apple.com/en-us/111785) is based on cellular service. Exclude it as evidence of disconnected hosting. Test [local network permission](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy), sleep and background disconnect. |
| Linux | Join first. A compatible adapter may let [NetworkManager](https://networkmanager.pages.freedesktop.org/NetworkManager/NetworkManager/nmcli.html) host. | Require modern link protection. Refuse weak fallback. Check that the network manager has no upstream to share. |
| macOS / Windows | Use a shared LAN or join the temporary hotspot. [Internet Sharing](https://support.apple.com/guide/mac-help/share-internet-connection-mac-network-users-mchlp1540/mac) and [Mobile hotspot](https://support.microsoft.com/en-us/windows/experience/connectivity-networking/use-your-windows-device-as-a-mobile-hotspot) are manual options to evaluate. | Record hosting as unsupported if it requires an uplink. Check local firewall and permission prompts without changing global protections. |
| Browser or Python peer without strict routing | Use only for roles whose advertised policy can be enforced. | The Python peer explicitly refuses to start under `local_only`. Never retry with broader permissions. |

## What the lab proved

On 2026-12-26, two processes of the [PeerDrop 0.1.0 Linux x86-64 release](https://github.com/Today20092/peerdrop/releases/tag/v0.1.0)
ran with fresh homes inside a network namespace containing only loopback. See the
[`native` entry](compatibility/bridges/targets.json) for the source revision and the SHA-256
of the archive and binary. The [harness](../../interop/studies/handoff.py) uses the Python link codec,
then runs the Rust CLI on both ends. All prompts in this lab are answered by a test script.
One illustrative run follows. Times are milliseconds from each command's start.

| Case | Receiver ready | Send to question | First positive sender progress | Send to outcome | Verified destination bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| QR payload, approve | 5 | 8 | 13 | 19 | 262,144 |
| Explicit address and checked ID, approve | 5 | 8 | 13 | 19 | 262,144 |
| Decline | 5 | 8 | — | 17 | 0 |

An attempt with a different expected ID at the same address ended with `connection_lost`
before an offer. The correct ID succeeded immediately afterwards. The first progress value
is sampled on the CLI's own clock. This does **not** measure discovery, camera scanning,
first byte at the receiver, RF performance or human decision time. Run only a trusted local
build on Linux with Bubblewrap and a synced Python environment.

```sh
sh interop/studies/isolated.sh handoff /absolute/path/to/peerdrop
uv run --frozen --project interop/python pytest -q interop/python/tests/test_v2_deadlines.py interop/python/tests/test_direct_stream_map.py
uv run --frozen --project interop/python pytest -q interop/python/tests/test_v2_fixtures.py interop/python/tests/test_v2_receipt.py -k 'qr_code or hints_that or looked_up_only or cannot_enforce or effective_limits or lost_path'
```

## Constrained links

Read [§3.4](peerdrop-v2.md#34-deadlines) as independent clocks. A real change in an item,
including moving bytes of the **same** file, restarts the no-change clock. A peer's progress
report alone cannot keep that clock alive. A 60 s data gap can end a receive earlier.
A 30-minute transfer can complete if bytes keep moving. Keep the separate hashing, answer,
cancel and pause deadlines. This is guidance for the existing rule.

* The [Python clock tests](../../interop/python/tests/test_v2_deadlines.py) drive both sides
  past ten minutes with movement every 59 s. Sender and receiver stop after 600 s and
  60 s of subsequent silence respectively. Increasing remote counters alone still expire at
  600 s. The [Rust tests](../../crates/peerdrop/src/v2/session.rs#L361-L390) model 30 moves
  and a true stall. The [path loss trials](../../interop/python/tests/test_v2_receipt.py#L336-L398)
  exercise an interrupted item and recovery under other policies.
* For a low-memory trial negotiate [§4.5](peerdrop-v2.md#45-limits) limits of one concurrent
  data stream, one transfer, 4,096 control bytes, 65,536 list bytes, one item per page,
  one total item and 255 path bytes. Choose a single small file that fits both peers.
  Raise limits only by mutual negotiation. Skip optional experiments. A slow link does
  not justify lowering a floor or silently changing a deadline.

## Physical evidence still needed

Repeat with Android hosting for iOS and desktop, Linux hosting for Android and iOS, then
two desktops. Reverse the transfer direction independently of who hosts. Record unavailable
roles explicitly. Test a shared network with blocked multicast and then with client isolation.
In the first case use direct addressing. In the second, client-to-client traffic can be blocked
even with a valid address. Ask to move to a different permitted hotspot, or stop. Never scan
a subnet or silently add a relay.

Try denied permissions, failed join, app backgrounding, sleep, stale address, rotated identity,
revoked contact, a still-valid independent token, disconnect during transfer, retry and cancel.
Use fresh synthetic files and the [phase definitions](../benchmarks/trials.md). For each row
record OS and app versions, role, route, permissions, join time, discovery time, time to
first byte, confirmation time, verified bytes, terminal outcome and cleanup. Use null for
unobserved times. Exclude identities, links, addresses, SSIDs, credentials, codes and device
names from reports. Keep the [network-change trial](local-only-platforms.md#physical-trials-of-a-network-change)
separate. Report BLE wake observations under [#19](https://github.com/Today20092/peerdrop/issues/19).
A sighting proves neither authorization nor Bluetooth file transfer.
