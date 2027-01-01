# How many volunteer relays to give the transport

A peer that uses [volunteer relays](../protocol/peerdrop-v2.md) gives iroh up to eight from the list. The [command guide](../commands.md#run-a-relay-for-others) explains how to opt in. Both trials here used iroh 1.6 on loopback. Neither measured a real network.

## Time to a home relay

On 19 December 2026 a new peer on Linux (i5-4460) started with N relays and waited until its link named a relay. Five starts for each N, in milliseconds, sorted:

| Relays given | Time to a home relay (ms) | Relay connections in 5 starts |
| ---: | --- | ---: |
| 1 | 3027, 3068, 3079, 3081, 3089 | 5 |
| 5 | 3045, 3069, 3083, 3097, 3101 | 5 |
| 20 | 3080, 3103, 3136, 3147, 3148 | 5 |
| 50 | 4730, 4793, 4889, 5671, 5742 | 5 |

- With one to twenty relays each start took about three seconds.
- 50 relays add 1.7 to 2.7 seconds.
- The connection count left out the HTTPS probes and did not track later changes of home.

## Traffic before the first home relay

On 28 December 2026 we repeated the trial at `dcbf6558` on Linux under WSL 2,
in a network namespace with only loopback up. Each row shows five starts
in order of elapsed time and the median of each byte count. Every row had
five relay connections in those starts. A sixth peer stayed up for 60
one-second samples of its home relay. No sample lacked a home.

| Relays given | Time to a home relay (ms) | Bytes at all relays | Bytes at the other relays | Changes of home |
| ---: | --- | ---: | ---: | ---: |
| 1 | 214, 215, 217, 218, 219 | 3,735 | 0 | 0 |
| 5 | 216, 218, 219, 220, 227 | 10,311 | 6,574 | 0 |
| 8 | 221, 222, 223, 224, 224 | 15,237 | 11,501 | 1 |
| 12 | 229, 231, 231, 233, 233 | 21,811 | 18,075 | 1 |
| 20 | 247, 247, 248, 264, 274 | 34,952 | 31,218 | 0 |
| 50 | 504, 517, 541, 570, 634 | 216,723 | 210,040 | 1 |

The relay counts TCP payload in both directions, including TLS. We read
each counter before startup and again when the link first named a relay.
The other relays saw probes without the home connection. That column
leaves out probes of the selected relay and all packet headers. A switch
and return between samples would go unseen.

Giving iroh eight relays took a median 223 ms and 15,237 bytes. With
twenty it took 248 ms and 34,952 bytes. Keep eight as the limit for now.
The test gives iroh every relay in the row directly. It skips the command's
selection and reach checks. In normal use the command probes at most twelve
and gives iroh at most eight. The machine and network configuration differed
from the first trial, so the two sets of times cannot establish a speedup.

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

A peer with two volunteers is at home on one. In an earlier run, it took 50.3 seconds to change home after that relay stopped. The full link now gives the home relay first and the first different candidate from the checked list second. Both may receive connection attempts. A QR code keeps at most one. The transport still has one home at a time.

The library test `a_file_goes_on_over_another_relay_when_its_own_stops` stops the first relay while a file is arriving. It waits for the receiver to change home and tries the same delivery again, using the relay hints from the original link. It requires a positive resume offset, the other relay and an exact copy. With more candidates the new home may be outside the link. No test has used public relays.

The next three sections are in order of time. [The last one](#leaving-a-dead-relay-31-december-2026) has the numbers of today: about six seconds for a relay that stopped and about eight for a silent one.

### The command with two volunteers, 28 December 2026

At `983a05cf` we ran one sender, one receiver and two announcing TLS relays, each in its own Linux network namespace on one computer. Only the relays could reach both peers. A test name on each benchmarking address and a temporary certificate authority let the command run its normal checks. Both peers found two entries. With announcements off, the receiver found none.

We cut the busy relay after the receiver had kept 1,310,688 of 5,242,883 bytes. In one trial we stopped the process. In another we dropped every packet to and from it. Each row used a fresh home for each peer and the original invitation throughout.

| What the sender did | Relay stopped | All packets lost |
| --- | ---: | ---: |
| One attempt, time to `connection_lost` | 30.224 s | 30.225 s |
| Explicit `peerdrop retry` at 67 s, time from cut to receipt | 68.103 s | 71.079 s |
| Up to three attempts, time from cut to receipt without another command | 64.016 s | 63.981 s |

All four recoveries used the other relay and resumed at 1,310,688 bytes. Each left one matching file. The 67 seconds were a deliberate wait before the explicit retry. These single observations do not meet the eight-second goal.

With the same kind of invitation, `local_only`, `direct_only` and `private_only` each sent zero bytes from the sender to either volunteer. Each policy also refused the volunteer switch with `usage`. The positive control used `auto` with the switch, saved the file and recorded `volunteer_relay` on both sides.

### Checking for another home when the first goes away

With at least two distinct volunteers, a peer that loses its home relay, or
fails to connect to it, asks iroh to measure the candidates again. It asks
at once, then every 15 seconds until a relay is connected. If the home goes
away twice in that interval, the second check waits until the interval ends.
A reconnection cancels that wait.
The peer keeps the transfer open while the transport decides whether the
connection is lost.

We repeated the three-attempt transfer above with the command at
`c12438c6` and with the same code plus the new check. Times start at
the cut, or at the same byte count for the uninterrupted transfer.
Each cell is one run on one Linux host.

| Time to a matching file and receipt | Before | With the new check |
| --- | ---: | ---: |
| Uninterrupted | 4.020 s | 3.999 s |
| Home relay stopped | 57.154 s | 36.028 s |
| Home relay lost all packets | 56.991 s | 36.026 s |

In both failures the other relay carried the rest of the file. The first
new bytes arrived after 32.3 seconds. The interrupted connection still
took about 30 seconds to time out. There is no live standby connection,
and neither trial met the eight-second target.

We also cut the sender off from both relays for 6.4 seconds. It finished
without a retry. A 1.75-second interruption at the busy relay, a sender
limited to 80 KiB/s and a 140 ms delay on each relay interface also
finished without a retry. Each run left one file with the expected bytes.

### Leaving a dead relay, 31 December 2026

QUIC waits 30 seconds for a silent relay. iroh 1.7 fixes that time for
paths through a relay and offers no setting. It also keeps a connection on the relay it
began on, and sends new connections to the same peer there while an old one
is open. So the peers now end a connection whose relay is dead, and the
next attempt goes on over the other relay of the link:

- During a transfer that only a relay carries, both sides ask every 250 ms
  for a sign of life. The side that was dialled does so only for a peer whose offer it took. After 2 seconds without one, or four round trips if
  that is longer, the relay is suspect.
- The side that dialled ends the connection only if the peer answers over
  another relay of the link. It asks with a key made for this one question.
- The other side checks whether it can reach itself over its home relay, once
  for all its silent peers. If not, it asks iroh for a new measurement. It ends the connection once it is
  at home on another relay and the old one still does not answer.

The test `relay_failover` runs two peers and two TLS relays on one Windows
computer. The peers have no other way to each other. The relay in use answers after 40 ms and the
other at once. Files are generated, and the sender is limited to 1 MiB/s.
It makes up to three attempts with the waits of the command. Each cell gives the
time from the cut to the next byte on the receiver's disk, in three runs of a debug build.

| Relay | Home of the sender | Before | Now |
| --- | --- | ---: | ---: |
| Process stopped | the same relay | 32.08, 32.09, 32.09 s | 5.80, 6.02, 6.06 s |
| Process stopped | the other relay | 32.08, 32.08, 32.09 s | 5.76, 5.77, 5.80 s |
| All packets lost | the same relay | 32.10, 32.12, 32.13 s | 8.39, 8.40, 8.42 s |
| All packets lost | the other relay | 32.07, 32.08, 32.08 s | 8.37, 8.39, 8.43 s |

Where the time goes, in seconds after the cut:

| Step | Stopped, before | Stopped, now | Silent, before | Silent, now |
| --- | ---: | ---: | ---: | ---: |
| The receiver is at home on the other relay | 2.5 | 2.5 | 18.6 | 5.2 |
| The old connection ends | 29.9 | 3.6 to 3.9 | 29.9 | 6.2 |
| The next attempt starts, after the 2 seconds of the command | 32.0 | 5.7 | 32.0 | 8.3 |
| Connected, accepted and the next byte | 32.1 | 5.8 to 6.1 | 32.1 | 8.4 |

The faster check for another home (#449) gives the 2.5 seconds for a relay
that stopped. Alone it does not shorten the transfer, because the old
connection waited for its timeout.

What is left for a silent relay is mostly fixed. iroh gives a measurement
3 seconds before it calls a relay gone, and the command waits 2 seconds
before its second attempt. A receiver that knows neither the sender nor a
token waits up to 6 seconds more in each attempt for a local path before it
asks its owner
([specification, §9.1](../protocol/peerdrop-v2.md)).

The same test holds these cases to one attempt over the first relay:

- 500 ms of delay each way, and 600 ms more for one piece in twenty.
- Six seconds without any relay.
- Six seconds in which the sender's program stands still, while another
  relay is faster.
- A change of the receiver's home during the transfer.

Each side takes the end that the other side gives the connection for a lost
connection: it keeps the part of the file, and the next attempt goes on from
there. `peerdrop send` with one attempt says `connection_lost`, and with three
it finishes over the other relay (the test `relay_failover` of the command).

With `private_only`, a silent relay leads to no connection to another relay
that a link names but the owner did not list.

### When iroh changes a home relay that works

The plan was to change the home only on failure or for a relay that is
clearly faster. iroh has such a rule: a new relay has to take at most two
thirds of the time of the old one. But it forgets the old home at each full
measurement: every 5 minutes, after a change of network, and when the list of relays
changes. For relays that offer only HTTPS, such as `peerdrop relay` without
address discovery (all of them when this was measured), every second
measurement comes back empty and has the same effect.

On 31 December 2026 a peer was at home on a relay that took 434 ms per
probe. We opened one that took 372 ms, only 14 % less. The peer moved there
within 50 seconds. iroh has no setting for this, and PeerDrop does not work
around it. A running transfer stays on its relay, so the cost is a new
connection to a relay now and then.

## A list that is mostly dead or hostile

The test `a_list_that_is_mostly_dead_or_hostile_costs_a_bounded_time` uses one past success and three names for a closed port on IPv4 loopback. Seven names in a different range point to a silent listener on IPv6 loopback. Exactly two connections reach that listener per round. The probes share a 3 second budget. The test allows 3.5 seconds to choose the working relay, then the same time to return an empty list without changing scores after it stops.

Fetching the list has its own bound of 4 seconds, at most once an hour. So the worst start costs 7.5 seconds more than a start without volunteer relays, and a start with a fresh list 3.5 seconds at most.

## Run them again

The traffic trial used the release profile with line tables and debug
assertions for the two PeerDrop packages. Run the test in a fresh network
namespace with no external route and its loopback interface up. The ignored
measurement creates the relays and their temporary certificates itself.

```sh
CARGO_PROFILE_RELEASE_DEBUG=line-tables-only cargo test --locked --offline --release \
  --config 'profile.release.package.peerdrop-cli.debug-assertions=true' \
  --config 'profile.release.package.peerdrop.debug-assertions=true' \
  -p peerdrop-cli --all-features --bin peerdrop -- \
  --include-ignored --nocapture --test-threads 1 a_peer_moves measure_the_time
```

The times for a dead relay come from a test that needs no network. It uses
loopback only:

```sh
cargo test --locked -p peerdrop --test relay_failover leaves -- --nocapture
```

## Not measured

- A real network: relays at different distances, a slow relay, packet loss. The delay and loss above were made on loopback.
- The times above with the command itself. They come from the library with the waits of the command.
- How often a nearby relay with a slow uplink gets chosen on a real network, or how much the local scores improve transfers.
- Recovery between independent public volunteers on different networks (#109).
