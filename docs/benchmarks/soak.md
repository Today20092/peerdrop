# Soak test of interrupted transfers

This run proves that a peer that runs for a long time can still deliver the next file correctly after many interruptions. Two peers run, each in its own process, and send files to each other. Peer A runs for the whole test. Peer B is killed and started again.

Each cycle sends one file and can interrupt it once:

| Fault | What happens |
| --- | --- |
| none | The file goes through. |
| midway | The receiver has part of the file when the attempt stops. |
| saved | The receiver saved the file and noted it, and the sender did not hear about it (a lost receipt). |

An interruption is one of these:

- **drop:** the sender lets its connection go.
- **restart:** B's process is killed and started again.

The sender then tries again with the same delivery until the file arrives. Each cycle checks three things: the sender reports the file as arrived, the receiver has published it exactly once, and the published file has the same BLAKE3 hash as the sent file.

## Run it

```sh
cargo test -p peerdrop --bench soak                       # the smoke run, about 15 s
cargo bench -p peerdrop --bench soak -- --minutes 180 --log soak.log --storage 268435456
cargo bench -p peerdrop --bench soak -- --seed 7 --cycles 42   # replays the first 42 cycles of seed 7
```

The smoke run is part of `scripts/check.py`. It runs each combination of direction, fault and interruption in turn, with seed 1. The long run takes its cycles from the seed, so the same seed gives the same cycles. The first line of the log gives the seed. If the run fails, the last line gives the cycle, and `--seed S --cycles N+1` replays the run up to that cycle.

The workflow `.github/workflows/soak.yml` runs the long run on Linux every Sunday. To start it by hand, run it with `workflow_dispatch` and give the minutes, a seed and the cycles. It keeps the log for 30 days.

## What fails the run

- A cycle that has not ended after 120 s (stalled progress).
- A file that was not published, was published twice, has the wrong name or has the wrong hash.
- `--storage`: when what both peers keep on disk, plus the log, is more than this number of bytes (256 MiB by default).
- After warmup (4 cycles in the smoke run, 20 in the long run), the run takes a sample of A. It takes another sample after the last cycle, when the connections have closed. The run fails if A grew by more than these limits:

| Measure | Limit |
| --- | --- |
| Heap memory | 16 MiB |
| Handles or file descriptors | 32 |
| Tokio tasks | 8 |
| Storage of both peers (delivery records) | 4 MiB |
| Unfinished files | none may be left |

The long run also writes a sample every 100 cycles, to show the trend.

## The log

The log contains only numbers and fixed words, for example `cycle n=7 from=b fault=saved how=drop bytes=1204353 gate=786432 attempts=1 ms=1545`. It never contains an id, a path, a link or a key, so you can share it as it is. The type `Fact` in `crates/peerdrop/benches/soak.rs` permits only a static word or a number, so no other text can get into the log.

## Results

Windows, unoptimised build, seed 54, 4 minutes: 184 cycles, all kinds. Between warmup and the end, A grew by 1.1 MB of heap, 7 handles and 5 tasks. The delivery records grew by 87 KB, and no unfinished files remained.

A killed sender sends no close. Before the receiver takes the next attempt of the same delivery, it waits for its silence deadline: 60 s in a release build (8 s in the smoke run). A dropped connection, a killed receiver and a lost receipt each recover in under 2 s.

## Limits

- Files resume from their prefix. The receiver does not take ranges here. `recovery.md` measures ranges.
- One delivery runs at a time, and it has one file.
- B runs on the same computer, over localhost.
