# Compare transfers and score fresh-agent trials offline

All numbers on this page are **synthetic**. They test the scoring rules. They do not measure
any product or model. [The utility](../../scripts/trial_report.py) reads one sanitized JSON file.
Omit `--table` for deterministic JSON. It starts no trials and reads no session logs.

```sh
python3 scripts/trial_report.py docs/benchmarks/transfer-example.json --table
python3 scripts/trial_report.py docs/benchmarks/agent-example.json --table
```

## Compare two transfers

[Version 1 example](transfer-example.json). Declare the sample count, timeout and exact build for
each app before collecting data. Randomize run order. Use one case per pair. The environment ID
refers to a separate public description of hardware, OS and network settings. The payload ID
identifies one repeatable set of bytes and files. Match both IDs, counts, direction, actual route,
storage, consent mode, completion guarantee, timeout, trial count, cache and evidence source.
Keep hardware, simulation and synthetic samples separate.
Use a two- or three-part numeric release (optionally prefixed by `v` or suffixed by `-rc1`,
for example) or a full lowercase 40- or 64-digit hex revision. Branch names cannot pin a build.

Each slot is an observation, or null for missing data. The four [phases](ttfb.md#phases) are
discovery, connection, first byte and receipt, measured as elapsed microseconds on one monotonic
clock. A warm connection has zero discovery and connection time. For a weaker completion guarantee,
end timing at the stated event. A `sent` endpoint cannot establish receipt. Optional observations
are time to usability, manual consent and retry in µs, CPU milliseconds, peak resident bytes,
milliwatt-hours and redundant bytes. Unknown observations stay null. Failures, timeouts and
missing samples stay in the denominator and out of the times.

A complete matched pair permits comparison. An incomplete or unequal pair gets no ranking.
Use the same nearest-rank rule as [CI](perf.md). For five totals of 1, 2, 3, 4 and 5 ms,
the median is the third value and p95 is the fifth. With only five trials, p95 is just the
maximum. This utility reports no confidence interval or winner.

Comparison **comparable**

| Source | App | Success | Median µs | p95 µs | Missing | Timeout | Failed |
| --- | --- | --- | --- | --- | --- | --- | --- |
| synthetic | sample-a 1.0.0 | 5/5 | 3000 | 5000 | 0 | 0 | 0 |
| synthetic | sample-b 1.0.0 | 5/5 | 6000 | 10000 | 0 | 0 | 0 |

## Score a fresh agent

[Version 1 example](agent-example.json). Record each CLI, SDK, application or independent peer
trial separately. Give a fresh agent the same permitted references, pinned versions and clean
state. The [Blood guide](https://blood-lang.org/llms.txt) pairs a short starting path with
checked examples. Here use the [CLI trial](../protocol/agent-trials.md) or the
[independent build trial](../protocol/agent-build-trial.md) and check the receiver separately.
The [proposed time targets](https://github.com/Today20092/peerdrop/issues/180) are goals.

Supply only public version labels, tool and reference IDs, platform, network class, cold state,
tool calls, retries, input and output token counts, elapsed milliseconds, interventions and
optional cost in millionths of a US dollar. Do not submit a transcript, path, prompt, link or
secret. Missing cost is unmeasured. Missing effort counters make the record incomplete.
Use short public IDs beginning with a letter, with digits and hyphens. Reserve dots for version
numbers. Allowed references are `guide`, `spec`, `schema`, `fixtures`, `kit`, `cli`, `sdk`, `skill`,
`examples` and `source`. Use `kit` for the verification kit, including its published runner.
For independent builds, access to a PeerDrop implementation's `source`, `cli` or `sdk` gives
`implementation-access`. The trial stays in the denominator and earns no independent credit.
Review the IDs before sharing. The utility cannot tell whether a valid public label also names a
private resource or whether a reference was omitted.
For each track, use one setup per file. Changing the source, model, version, platform, network,
cold state, preinstalled tools or references starts a separate file. This prevents one success
rate from pooling different conditions.
A clean delivery requires an independent byte match at the intended destination, one copy, a
saved receipt and no intervention. An agent's own claim does not count as evidence. This score
covers the delivery task only. It cannot establish full protocol compliance.

| Source | Track | Claimed | Verified clean | Observations |
| --- | --- | --- | --- | --- |
| synthetic | cli | True | False | wrong-bytes |
| synthetic | sdk | True | False | unconfirmed |
| synthetic | application | True | False | duplicate |
| synthetic | application | True | False | assisted |
| synthetic | independent | True | False | unverified |
| synthetic | independent | True | True | one saved copy |
