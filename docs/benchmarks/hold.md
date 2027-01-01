# A 10 GB file through a holder

The experiment [`x-peerdrop-hold`](../protocol/extensions/x-peerdrop-hold.md), measured with
[its example program](../protocol/extensions/x-peerdrop-hold.md#try-it) on 31 December 2026. The sender S, the
holder H and the recipient R were three programs on **one computer over loopback**. This says how much
disk, memory and reading it costs. It says nothing about the speed of a phone or of Wi-Fi.
[The run with a phone](#the-run-with-a-phone) is still to do.

> **Don't quote the seconds as a speed.** This is one sample of each case, on one computer, over loopback and with
> a build that has debug assertions on.

## What came out

- **S needs no room for a second copy.** It never had more than 11 KB of extra files, and at most 29 MB of memory.
- **S was free to go after 50 s**, when H had confirmed the whole copy. No process of S ran during the pickup.
- **A cut costs little.** With each leg cut at 5 GB and H started again each time, S was free after 62 s. H wrote less than
  9 MB more than the encrypted file is long, so the first half didn't travel again.
- **But S reads its half again from the disk after a break**, to check it: 15 GB in all for this 10 GB file.
- **R had one file with the right SHA-256 digest in every case**, and H kept none of its bytes afterwards.

| Case | S is free after | Pickup | S read from disk | Extra disk S / H / R | Peak memory S / H / R |
| --- | ---: | ---: | ---: | ---: | ---: |
| Held | 50.2 s | 41.1 s | 10 GB | 0 / 10.0 / 10.0 GB | 28 / 30 / 32 MB |
| Held, each leg cut at half, H restarted | 61.7 s | 61.9 s | **15 GB** | 0 / 10.0 / 10.0 GB | 28 / 27 / 31 MB |
| R takes it directly at once | 38.4 s | – | 10 GB | 0 / 0 / 10.0 GB | 27 / 24 / 27 MB |
| R takes it directly when H has half | 99.7 s | – | **15 GB** | 0 / 5.0 / 10.0 GB | 29 / 27 / 27 MB |
| No holder, R fetches from S | 50.2 s | – | 10 GB | 0 / – / 10.0 GB | 26 / – / 25 MB |

[All numbers](hold-windows-2026-12-31.json). The file has 10,000,000,000 random bytes, and its encrypted copy is
152,592 bytes longer. In the fourth row the time includes the 5 GB that went to H before R said yes.

H and R read again too. In the cut case H read 20 GB and R 10 GB. Without a cut H read 10 GB and R almost nothing.

## What this does not show

- **One run of each case**, so the times are samples and not a comparison of speed. All three programs shared one
  processor and one SSD (Intel Core i5-10400F, 16 GB, Windows 11). The computer was not reserved for this run.
- **The build** was optimized but had debug assertions on, as only such a build stays on the loopback address.
- **The code has changed since.** The run used commit `b53baecf`, before #477 and before the example moved off the main
  thread. Only runs of 60 MB and less were made after that.
- **Bytes on the wire** were not measured. What H and R wrote to their disks stands in for them, without what the network adds.
- **Energy** was not measured. There is no meter here.
- **S was "switched off"** by the end of its process, and each cut was a killed process. No device lost power.
- H was restarted in the same step as each cut. If only S dies, H answers `Busy` until it notices, as
  [#263](https://github.com/Today20092/peerdrop/issues/263#issuecomment-8263643112) says.

## Run it again

On Windows. The file, H's copy and R's copy need 30 GB together, so have 60 GB free:

```sh
CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true \
  cargo build --locked --release -p peerdrop --features unstable-hold --example hold --example pair --example share
python scripts/hold_trial.py target/release/examples WORK_FOLDER 60000000         # a minute, checks that it stays on loopback
python scripts/hold_trial.py target/release/examples WORK_FOLDER 10000000000 out.json   # 10 minutes
```

The script stops if one of the programs listens on an address that isn't loopback, and deletes WORK_FOLDER at the end.

## The run with a phone

The phone is S. H is a computer on the same Wi-Fi, and R a second process on it or a third device. **Nobody has tried these steps yet.**

**For the owner**

1. Phone: 12 GB free, 50 % battery or on a charger, USB debugging on. For a Wi-Fi-only run, put all devices on the
   same Wi-Fi without internet access and turn off mobile data, VPNs and other network connections.
2. Computer: 25 GB free, or 15 GB if R is another device.
3. Connect the phone by USB and allow the computer on the phone's screen.
4. The computer may ask once each whether `pair` and `hold` may use the network. Allow them for private networks only.
5. **When the agent says "held", switch the phone off completely.** Leave it off until the agent says "saved".
6. Switch the phone on again and connect it, so that the agent can ask how it ended and delete the test files.

**For the agent**

1. Build `hold` and `pair` for the phone, without debug assertions:
   `cargo ndk -t arm64-v8a --platform 28 build --locked --release -p peerdrop --features unstable-hold --example hold --example pair`.
   Build the same two for the computer.
2. Use one folder on the phone, `/data/local/tmp/peerdrop-hold`: push both programs there, keep HOME there, and make the
   file there with `head -c 10000000000 /dev/urandom`. Install no app and touch nothing else. Note its `sha256sum`.
3. Pair each two devices, then `keep`, `choose` and `meet`, as in [Try it](../protocol/extensions/x-peerdrop-hold.md#try-it).
   Use `--local` with every `hold` command. `pair` has no such option. Both skip relays and public address lookup,
   but can still try public or VPN addresses in a link.
4. Start `send` on the phone. When H's `state/uploads` has 5 GB, kill it and restart H with `keep`. Run the same `send`
   with H's new link until it prints `"may_disconnect":true`. Note the time from the first start.
5. While it runs, note `VmHWM` in `/proc/PID/status` and `du -s` of HOME on the phone. Both should stay small, as above.
6. Tell the owner "held". Once the phone is off, restart H and start `receive` for R. Kill R at 5 GB, restart H, start `receive` again.
7. Compare the digest and check that there is one file. Tell the owner "saved".
8. Ask with `status H_LINK` on the phone: the outcome is `saved`. Delete `/data/local/tmp/peerdrop-hold` and the files on the computer.
