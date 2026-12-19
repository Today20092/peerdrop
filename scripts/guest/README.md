# PeerDrop Check

Extract the whole kit. Open PeerDrop Check on Windows, Start.command on macOS
or run `./"PeerDrop Check"` on Linux. These test binaries are unsigned.
Keep OS protections on. Linux needs glibc 2.35 or newer.

1. **Self** runs two temporary peers on this computer. No second device needed.
2. **Join** sends only a built-in 1 MiB sample. Choose 2 and give the path to
   a trusted host's invitation file. On Windows you can drag it into the
   console. The host should confirm a SHA-256 pass.
3. **Host** creates a private invitation. Send that file privately to
   one tester. Keep the window open. It expires after ten minutes or one
   transfer. Whoever has it can upload up to 1 MiB to a temporary inbox.
   Never post it publicly. Delete downloaded copies after the test.

## Standard and Extended benchmarks

Quick (above) is the default. The larger suites run only when you name them,
and the host and the guest must name the same one. From a terminal in the kit
folder (on Windows, `& ".\PeerDrop Check.exe"` in place of `./"PeerDrop Check"`):

```sh
./"PeerDrop Check" host standard                      # on the host
./"PeerDrop Check" join standard /path/PeerDrop.invite  # on the guest
./"PeerDrop Check" host extended
./"PeerDrop Check" join extended /path/PeerDrop.invite
./"PeerDrop Check" self standard                      # one computer, or: self extended
```

Or open the kit and choose 4.

| Suite | Files, in MiB | Total | Time limit | Free temporary space on each side |
| --- | --- | --- | --- | --- |
| standard | 1, 100 | 101 MiB | 30 minutes | 300 MiB |
| extended | 1, 10, 100, 1024, 256 | 1391 MiB | 2 hours | 3 GiB (6 GiB for self) |

The last extended file is sent at 4 MiB per second, paused partway and resumed
as the same transfer. It passes only if the retry reports bytes that were kept.

One invitation covers the whole suite. It allows one transfer for each file,
at most the suite's total size, and expires with the suite's time limit. Whoever
has it can upload that much to the host's temporary inbox. The files are
generated, not yours. The host computes each SHA-256 itself, checks the file and
deletes it. The host stops 15 seconds after the last file.

Each receipt line gives the size, the time (connection setup included; for the
paused file, the pause and the rate cap too) and the final path. These numbers
describe one run on one network. The kit holds no earlier version to compare
with.

## Network and privacy

Host and Join use the normal PeerDrop internet route, including public
discovery and possible relay fallback. Peers can learn each other's network
addresses. Use trusted invitations only. No VPN or account is required.
Ctrl+C cancels. Temporary state is removed on normal exit. The guest's
elapsed time includes connection setup. The final path can change during
a transfer. Share only the receipt and verification lines.

## Running the npm archive

With Node 18 or newer, run `npx --offline --yes ./peerdrop-check-0.1.0.tgz`
from the download folder. Append `self`, `host`, or `join FILE` to skip the
menu. For example, append `host standard` to receive the Standard suite.
The universal package contains Windows x64, Linux x64 and arm64 with glibc
2.35 or newer, and Intel and Apple silicon macOS builds. It has no install
script. Windows ARM64 and musl Linux have no native build in this package.

A browser guest can join only a Quick test. Browser traffic goes through
a relay. Public discovery and relay infrastructure operated by n0 may see
addresses and peer identifiers. A successful Self test checks software on
one machine. Use two devices on separate networks to check internet transfers.
