# How many volunteer relays to give the transport

A peer that uses volunteer relays ([§11.8](../protocol/peerdrop-v2.md), [guide](../commands.md#run-a-relay-for-others)) gives iroh a few relays of the list, not all. These measurements chose the numbers. All of them ran on 2026-12-19 on one machine (Linux, i5-4460), with every relay and every peer on loopback, iroh 1.6. They show how iroh behaves with many relays. They do not show a real network: there is no latency, no loss and no relay that is far away.

## Time to a home relay

A new peer starts with N relays and waits until its link names a relay. Five starts for each N, in milliseconds, sorted:

| Relays given | Time to a home relay (ms) | Relay connections in 5 starts |
| ---: | --- | ---: |
| 1 | 3027, 3068, 3079, 3081, 3089 | 5 |
| 5 | 3045, 3069, 3083, 3097, 3101 | 5 |
| 20 | 3080, 3103, 3136, 3147, 3148 | 5 |
| 50 | 4730, 4793, 4889, 5671, 5742 | 5 |

- Up to 20 relays cost no time: the 3 seconds are there with one relay too.
- 50 relays add 1.7 to 2.7 seconds.
- The peer holds one relay connection, whatever N is. The probes of the other relays are HTTPS requests, which this count leaves out. Probe traffic in bytes was not measured.
- How often the home relay changes while a peer runs was not measured: on loopback every relay is equally near.

So the peer gives at most 8, and probes at most 12 to find them. 8 is well inside the range that costs nothing, and leaves room for relays that stop.

## How the command picks those 8

With `--experimental-volunteer-relays` in `auto`, up to 4 recent successes without a probe penalty get first chance at the 12 probes. The command times each complete reach check, including DNS, TLS, the signed entry and `/ping`. It groups successful checks into 50 ms buckets (under 50 ms, 50 to under 100 ms, and so on), shuffles within each bucket and takes the quickest buckets first among equally reliable relays.

At most two probes can connect to one IPv4 /24 or IPv6 /48. The client allows up to one second of the three for parallel DNS lookups. It reserves addresses in the original order, so a quick lookup cannot displace a past success. A failed connection uses its slot. Only relays that answer qualify.

If no relay answers, the device may be offline, so the scores stay unchanged. Otherwise a failed check or timeout adds 8 penalty points, capped at 255. Each full hour since the last check halves the penalty, as does each successful check, rounding down. The one-second DNS cutoff, a local refusal such as the network cap and an entry with an invalid signature, lifetime, address or key carry no penalty. The command has no event that attributes a failed transfer to a relay.

The command keeps owner-only notes for up to 512 relay URLs, with no peer or file identifiers. It times a volunteer from acceptance until delivery. A sender can queue its last byte well before delivery. When the path changes, the command discards the old sample and starts at the first report on the new path. Only the last path of a successful attempt counts.

A failed, cancelled or partial attempt leaves the rate unchanged. The command ignores samples below 1 MiB. A sender using `--max-rate` also skips the measurement. Compression, a limit on the other device and either device's disk can still affect the result.

- Below 128 KiB/s, the relay stays off the shortlist for a day while any unmarked relay answers. A later qualifying sample at or above the threshold clears this restriction.
- Otherwise, the command uses a Peak EWMA of bytes per second. A lower rate takes effect at once. A higher rate moves the estimate halfway to the new sample. After a day without a sample, the rate is unknown.
- When more than 8 qualify, the command applies Power of Two Choices across the cutoff. It shuffles relays with known speeds separately inside and outside the first 8, then pairs them without replacement. For equal penalties, a challenger with at least twice the estimated speed takes the slot. The twofold margin limits changes from small differences. Unknown rates keep their positions.

For example, a 256 KiB/s relay with the quickest check can lose its slot to a 512 KiB/s relay in ninth place. This is a fixed test case. The thresholds have not been tuned on a live network. With 8 or fewer eligible relays there is no contest for slots. [iroh receives a map](../../crates/peerdrop/src/node.rs) and still chooses and switches its own home relay.

## A relay that stops

A peer with two relays is at home on one. That relay stops. The peer's link named the other relay 50.3 seconds later (one run).

A transfer that needs the relay in those seconds does not go on by itself. It ends with `connection_lost` or `no_route`, and `peerdrop retry ID` continues from what arrived. A new peer does not wait: it probes before it starts and leaves out a relay that does not answer.

## A list that is mostly dead or hostile

The test `a_list_that_is_mostly_dead_or_hostile_costs_a_bounded_time` uses one past success and three names for a closed port on IPv4 loopback. Seven names in a different range point to a silent listener on IPv6 loopback. Exactly two connections reach that listener per round. The probes share a 3 second budget. The test allows 3.5 seconds to choose the working relay, then the same time to return an empty list without changing scores after it stops.

Fetching the list has its own bound of 4 seconds, at most once an hour. So the worst start costs 7.5 seconds more than a start without volunteer relays, and a start with a fresh list 3.5 seconds at most.

## Run them again

```sh
cargo test -p peerdrop-cli --bin peerdrop -- --include-ignored --nocapture --test-threads 1 a_peer_moves measure_the_time
```

## Not measured

- A real network: relays at different distances, a slow relay, packet loss.
- How often a nearby relay with a slow uplink gets chosen on a real network, or how much the local scores improve transfers.
- A whole transfer through a volunteer relay from the command. The reach check refuses a relay at a private address, so it cannot run on one machine. It needs a relay with a name and a trusted certificate (#109).
