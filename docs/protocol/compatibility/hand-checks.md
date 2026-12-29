# The rules that the kit leaves to a person

**An AI agent (Claude Opus 5.6) checked them on 27 December 2026. No person has repeated it.** It covers the `peerdrop` command and the Python peer at `231cf5bd`. The clean-room client was not checked: it is a trial, not for use.

"Live" is a run between two programs with generated files. "Capture" is `tcpdump` on Linux. "Test" is in this repository and passed on that commit. The live runs used builds of the same day, before and after it, with the same code for these rules. "Read" is a look at the code only.

The 27 December checks covered download marks on Windows only. The [Rust](../../../crates/peerdrop/src/folder.rs) and [Python](../../../interop/python/tests/test_v2_fixtures.py) tests now check macOS too. See the [release checks](../../benchmarks/release-verification.md) for the builds tested.

| Rule | `peerdrop` | Python peer |
| --- | --- | --- |
| `transport.window` | Read and test on iroh. The 2 MiB window follows the [recommendation for stacks that disconnect above 1,024 gaps](../peerdrop-v2.md#22-the-iroh-binding) | Read on iroh. The peer uses the transport's default of 1.25 MB |
| `route.fail_closed` | Capture and test: with no relay of its own that answers, `private_only` ends in `no_route`. A relay that a link names is never called | Test: all sixteen pairs of policies |
| `route.before_dialling` | Capture in Linux network namespaces. From before startup through a simulated network change, `local_only` sent nothing outside, DNS and VPN included | Not captured |
| `route.no_relayed_bytes` | Capture: the direct way was cut in the middle of a file, and none of it took a relay | Not captured |
| `progress.rate` | Test: a large tree is told of 4 times a second at most | Read and test. At least 0.25 s between messages |
| `result.saved` | Read: the data is synced, then the file gets its name, then the name is synced, all before `saved`. On Windows (NTFS, ReFS) the last sync covers earlier names too, which Microsoft promises for one file only | Read: the same on Linux and macOS. Windows does not let it sync the name |
| `result.no_names` | Live, every message read: a name was taken, the folder was gone, a share was gone. No path, new name or system error | Live, the same |
| `token.storage` | Live on Windows and Linux: only the owner has rights on the home and the link file | Live. A home that others could enter gave them new token files on Linux. Fixed with these checks |
| `receive.remote_strangers` | Live over a VPN: refused, in versions 1 and 2. Not tried over a relay | Test |
| `receive.reserve` | Test: a transfer that holds the room of a small drive, and a second one that then does not fit | Test: two transfers that fit only alone |
| `receive.contained` | Test: a folder is swapped for a link during a transfer | Test for links. Other files on Windows: read only |
| `receive.quarantine` | Live and test on Windows. The download carried `ZoneId=3` | Live and test on Windows |
| `delivery.reuse` | Test: what another peer sent, and a file that changed, are not used | It never reuses a copy |
| `link.policy` | Capture and test | Test: the hints that each policy allows, and no lookup of a name |
| `nearby.advertise` | Live: the record holds `v=2`, a random word and the address of the relay. Not the device's name | Not checked |

## Do it again

1. Start [Route verification](https://github.com/Today20092/peerdrop/actions/workflows/routes.yml) by hand on `main`. It runs `route-capture.sh` and `network-change.sh`. The run for this page: [52204060964](https://github.com/Today20092/peerdrop/actions/runs/52204060964).
2. As root in a Linux container with its own network: `scripts/nearby-check.sh path/to/peerdrop`.
3. Run `uv run --frozen --project interop/python scripts/check.py` for the tests. Each system checks its own download mark.

## Still open

- A loss of power during a transfer, on real hardware.
- A capture of the Python peer. It has no stable interface, and nobody ships it.
