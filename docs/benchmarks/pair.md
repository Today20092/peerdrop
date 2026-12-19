# Time to pair

This benchmark measures where pairing two new peers spends its time ([§11.3](../protocol/peerdrop-v2.md)), from the moment a person asks for an invitation until both peers trust each other. The host says yes at once, so no person's time is in any phase. It runs each case 30 times:

- **Link:** the host shows a link that holds a secret, and the guest opens it.
- **Both:** as Link, by an app that also makes a spoken code with every invitation, in case the guest would rather type one. Waft does this.
- **Code:** the guest types the code.

[`pair.json`](pair.json) holds every sample and the summaries. The code is [`pair.rs`](../../crates/peerdrop/benches/pair.rs).

## Run it

```sh
cargo bench -p peerdrop --bench pair -- --out ../../docs/benchmarks/NAME.json   # --trials N, --by link|both|code
```

It takes about ten seconds. `--out` starts from `crates/peerdrop`. `--by` runs one case alone, which shows the memory that it holds. `cargo test` pairs once by link and once by code, and checks no time.

## Phases

Both peers run in one process, so one monotonic clock (`Instant`) times every phase. Both are new in every trial: new keys, new nodes and an empty state.

| Phase | From | Until |
| --- | --- | --- |
| Invitation | The request | The host holds what it shows: the link, and the code if it makes one |
| Reach and hello | Invitation | The guest reached the host and both said `hello`. By code, it also proved the code |
| Trust | Reach and hello | The guest stored the host as paired |
| Whole | The request | Both peers stored each other |

## Results

One Dell Inspiron 3847 (i5-4460, Linux), loopback, release build, state on a memory-backed folder, 30 of 30 paired in every case. Medians, and the 95th percentile of the whole.

| Case | Invitation | Reach and hello | Trust | Whole | Whole, p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Link | 0.0 ms | 1.7 ms | 0.9 ms | 2.6 ms | 3.1 ms |
| Both | 0.2 ms | 1.8 ms | 0.7 ms | 2.9 ms | 5.9 ms |
| Code | 0.2 ms | 81.0 ms | 0.4 ms | 81.5 ms | 83.0 ms |

Before `open_code` came back at once (060f0c1, same machine and command):

| Case | Invitation | Reach and hello | Trust | Whole | Whole, p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Link | 0.0 ms | 1.7 ms | 0.7 ms | 2.6 ms | 4.7 ms |
| Both | 75.8 ms | 1.8 ms | 0.6 ms | 78.9 ms | 96.0 ms |
| Code | 80.6 ms | 82.7 ms | 0.4 ms | 162.7 ms | 177.8 ms |

## What the numbers say

- **Pairing itself takes under 3 ms here.** What took the time was the code: the number `w` that a code stands for is scrypt with N = 32768 ([§11.2](../protocol/peerdrop-v2.md)), about 76 ms and 32 MiB on this machine. That strength is a rule on the wire and did not change.
- **The host no longer waits for it.** `State::open_code` gives the code back at once and makes `w` on a thread of its own. Nobody can have typed the code by then. A guest that is faster waits for `w`. An invitation by link that is never typed pays nothing in time. The 32 MiB are still held for that tenth of a second, in the background.
- **By code, the two passwords are now made at the same time.** The guest has to make `w` too, and that is what is left: about 80 ms. A person takes far longer to type the code.
- **`open_code` read all 999 slots**, one file each. It reads only those that hold a code now. That was 2 ms of the invitation here, on a memory-backed folder. A disk, and Windows above all, pays more for each file it looks for.
- **A process that ends in that tenth of a second leaves a code that never worked.** Before, the code outlived it. The count of guesses and the single use hold over a restart as they did.

## What it does not show

- Loopback and a memory-backed folder: no network, and a write that costs nothing. A phone makes `w` several times slower than this machine.
- The number that started this, 133 ms for pairing in Waft on Windows against 4 ms before v2, comes from Waft's own benchmark. Its timer also covers what Waft does after PeerDrop is done. Nobody has measured Waft with this change yet.
