# Benchmark of a very large list

This benchmark measures what it costs to offer a very large tree. The items are folders, so only the offer and its answers go over the wire ([§6.5](../protocol/peerdrop-v2.md#65-paged-manifests)). The sender and the receiver run in one process. The receiver keeps its pages and its delivery record on the disk, and does not make the folders.

## Run it

```sh
cargo bench -p peerdrop --bench paging
```

`cargo test` runs the same sizes. The run fails if an item is not saved, if an item of the large tree costs 4 times the work of one of the small tree, or if it takes twice the memory.

The work is the processor time of the process, and not the time on the clock, so other programs on the computer do not decide the result. The cheapest of three runs counts for the small tree. The large tree runs again, up to three times, only if it looks too expensive. With a search through all earlier items for each item, which is quadratic, the run fails.

## Results

Windows, unoptimised build, other work on the computer at the same time:

| Items | Seconds | CPU µs per item | Peak heap | Bytes per item |
| --- | --- | --- | --- | --- |
| 25,000 | 2.1 | 91 | 26 MiB | 1,094 |
| 250,000 | 34.7 | 120 | 255 MiB | 1,072 |

The work and the memory of an item stay about the same, so both grow in line with the list. The peak heap is that of both peers together, without the 250,000 items that the test itself made. 250,000 is the most that the protocol allows in one transfer, so this is also the most that a list of such names can take.

A receiver reads the pages one at a time and keeps them on its disk. It holds the whole list in memory only after the last page passed every check. At most 8 paged offers run at once, and 4 of them can be those of strangers. Each run here is one offer of one stranger.
