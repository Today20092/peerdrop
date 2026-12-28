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

With `--experimental-volunteer-relays` in `auto`, up to 4 recent successes get first chance at the 12 probes. The command times each complete reach check, including DNS, TLS, the signed entry and `/ping`. It groups successful checks into 50 ms buckets (under 50 ms, 50 to under 100 ms, and so on), shuffles within each bucket and takes the quickest buckets first. This measures startup work, not a single round trip or file speed.

At most two probes can connect to one IPv4 /24 or IPv6 /48. After each name resolves, the client counts the address before it opens the connection. A failed attempt uses its slot. A relay marked slow for file bytes stays off the shortlist while any unmarked relay answers. iroh still chooses the home relay from the shortlist.

## A relay that stops

A peer with two relays is at home on one. That relay stops. The peer's link named the other relay 50.3 seconds later (one run).

A transfer that needs the relay in those seconds does not go on by itself. It ends with `connection_lost` or `no_route`, and `peerdrop retry ID` continues from what arrived. A new peer does not wait: it probes before it starts and leaves out a relay that does not answer.

## A list that is mostly dead or hostile

A list of 11 relays: one that works, five whose port is closed, and five that take a connection and never answer. The probe has 3 seconds for all of them together. The test `a_list_that_is_mostly_dead_or_hostile_costs_a_bounded_time` keeps the choice under 3.5 seconds, and the one working relay is chosen. With no working relay the choice is empty within the same bound, and the peer starts with the public relays as before.

Fetching the list has its own bound of 4 seconds, at most once an hour. So the worst start costs 7.5 seconds more than a start without volunteer relays, and a start with a fresh list 3.5 seconds at most.

## Run them again

```sh
cargo test -p peerdrop-cli --bin peerdrop -- --include-ignored --nocapture --test-threads 1 a_peer_moves measure_the_time
```

## Not measured

- A real network: relays at different distances, a slow relay, packet loss.
- Whether a relay that is near but slow gets chosen. iroh chooses by latency alone, so the peer remembers a relay that carried file bytes slowly and puts it last for a day. That rule is tested with fixed numbers, not on a line.
- A whole transfer through a volunteer relay from the command. The reach check refuses a relay at a private address, so it cannot run on one machine. It needs a relay with a name and a trusted certificate (#109).
