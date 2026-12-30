# `local_only` on Linux, macOS and Windows

What [version 2](peerdrop-v2.md) promises for `local_only`, which tests check each promise, and where they run. Issue #68.

**Tested revision:** [`89dd609125fa`](https://github.com/Today20092/peerdrop/commit/89dd609125fa3fa64940ad134ebb10085c0d80a9)
**CI run:** [https://github.com/Today20092/peerdrop/actions/runs/49558208386](https://github.com/Today20092/peerdrop/actions/runs/49558208386): [Linux](https://github.com/Today20092/peerdrop/actions/runs/49558208386/job/152590423724), [macOS](https://github.com/Today20092/peerdrop/actions/runs/49558208386/job/152590423769) and [Windows](https://github.com/Today20092/peerdrop/actions/runs/49558208386/job/152590423439) all passed

`python scripts/check.py` runs every test below; CI runs it on `ubuntu-latest` on every code PR and on `ubuntu-latest`, `windows-latest` and `macos-15-intel` on `main`, nightly, and `full-ci` PRs ([`check.yml`](../../.github/workflows/check.yml), [`full-ci.yml`](../../.github/workflows/full-ci.yml)). On macOS under CI, the mDNS tests run as root, because GitHub's runner does not let other programs use multicast (see `NEEDS_ROOT` in [`check.py`](../../scripts/check.py)). No test is limited to one platform.

A CI runner has one network, no VPN and no second device. So the tests use loopback in place of the network. A debug build reads its networks from the file in `PEERDROP_TEST_NETWORKS`, so a test can move one program to another network. The shell scripts in [`scripts/`](../../scripts/) check the same on the wire, with real network namespaces, a router and a VPN. They need Linux and root, and run by hand, not in CI. On a real machine with two interfaces, [`local-only-trial.py`](../../scripts/local-only-trial.py) records a network change on Linux or macOS ([Physical trials](#physical-trials-of-a-network-change)).

## Promises and their tests

Rust tests are in `crates/peerdrop/tests/` unless a path is given. `cli.rs` is `crates/peerdrop-cli/tests/cli.rs`. Python tests are in `interop/python/tests/`.

| Promise | Spec | Tests (Linux, macOS, Windows in CI) | By hand, Linux only |
| --- | --- | --- | --- |
| No relay, for control or for file bytes | §5.1, §5.2 | `routes.rs`: `a_peer_without_relays_calls_none_that_a_link_names`, `all_sixteen_pairs_keep_to_what_both_allow`. Python: `test_every_pair_of_route_policies` | `route-capture.sh` |
| No lookup service: no DNS, pkarr or DHT, not even for an `h=` name | §5.1, §10.1 | `node.rs` unit test `a_name_in_a_link_is_looked_up_only_if_lookup_is_allowed` | `route-capture.sh`: no packet leaves the network, DNS included |
| Refused before dialling when the link leads only elsewhere | §5.1 | `routes.rs`: `local_only_is_on_the_local_network_and_nowhere_else` (public, CGNAT and Tailscale addresses give `no_route` within 1 s). `cli.rs`: `version_2_sends_with_a_token_and_without_one` (`no_route`, also on retry) | `route-capture.sh` |
| Sockets only on the local networks and on loopback | §5.1 | `routes.rs`: `local_only_is_on_the_local_network_and_nowhere_else` (every socket private, and one on `127.0.0.1`) | `route-capture.sh` |
| What a local network is: private, loopback or link-local, on a network of this device, not a VPN | §9.1 | `lan.rs` unit tests: `local_is_private_and_on_a_network_of_this_device`, `a_link_local_address_is_of_one_network`, `a_vpn_is_not_local`, `a_network_that_reaches_past_the_private_ones_is_not_local` | `nearby-check.sh`: a stranger over the VPN is refused |
| No port mapping | §5.1 | none: the code sets `PortmapperConfig::Disabled` (`on_the_lan` in `node.rs`) | none: the capture counts neither the router, which is on the network, nor multicast |
| A call from outside is ignored, without an answer | §5.1 | `routes.rs`: `local_only_ignores_a_call_from_outside_and_answers_nothing` | `route-capture.sh`: a stranger knocks and gets 0 packets back |
| A connection that gets a path outside is closed | §5.1 | `routes.rs`: `local_only_closes_a_connection_with_a_path_outside_at_once`. Python: `test_a_connection_without_an_allowed_path_is_closed_at_once` | `network-change.sh` |
| A transfer that loses its last local path stops at once, keeps what arrived, and closes | §5.2 | `v2_pause.rs`: `a_lost_control_path_closes_though_pause_was_agreed`. `scenarios.rs`: `a_path_lost_during_a_pause_closes_at_once` | `network-change.sh` |
| This device leaving its network counts as a lost path; it goes on with new sockets, the same identity and the same records once back | §5.1, §5.2 | `cli.rs`: `a_sender_that_leaves_the_local_network_stops_and_goes_on_once_it_is_back`, `a_transfer_outlives_a_short_absence_from_the_local_network`, `a_receiver_that_moves_is_found_again_and_keeps_what_it_had` | `network-change.sh` |
| Sockets kept to their interface where the system may send by another one | §5.1 | Linux: every `local_only` test above starts a node, and a node does not start if a socket cannot be kept to its interface. No test reads the options back | `network-change.sh` |
| A peer that cannot enforce `local_only` refuses it before it has an endpoint | §5.1 | Python: `test_a_policy_this_peer_cannot_enforce_is_refused_before_there_is_an_endpoint`. `private.rs`: relays with `local_only` are refused | |
| mDNS is not lookup: `local_only` finds a peer by it, and dials only its local addresses | §5.1, §10.2 | `cli.rs`: `a_local_only_peer_is_found_nearby_and_sent_to_by_its_id`. `nearby.rs` unit tests | `nearby-check.sh` |
| `local_only` with every other policy gives local direct paths only | §5.2 | `routes.rs`: `all_sixteen_pairs_keep_to_what_both_allow`. Python: `test_routes`, `test_every_pair_of_route_policies`. The live exchange of `check.py`: the Rust peer sends with `local_only` to the Python one | |

## What differs by platform

- **Keeping a socket to its interface** (§5.1). Linux sends from an address by any interface that leads to the destination, so the Rust SDK sets `IP_UNICAST_IF` and `SO_DONTROUTE` on each socket. Windows sends only by the interface that has the address, so it needs neither. macOS may do as Linux does, and the Rust SDK sets nothing there. **So on macOS the SDK does not meet this MUST:** once the Mac leaves the network, some encrypted packets may go by another way, such as a VPN, until the 100 ms check of §5.2 sees it. The command guide says so ([Stay on this network](../commands.md#stay-on-this-network)). The fix is `IP_BOUND_IF`, once a real Mac with a VPN can show the problem and the fix.
- **mDNS** (§10.2). The SDK's mDNS ([`crates/peerdrop/src/mdns/swarm`](../../crates/peerdrop/src/mdns/swarm/)) sends on the interface that the system chooses for multicast, one only. Where a VPN takes all traffic, that may be the VPN. Nothing in PeerDrop checks it. A device with two local networks is seen on one only.
- **Interface kinds** (§9.1). The SDK counts a point-to-point, PPP, SLIP or tunnel interface as a VPN, and on Windows also one of type "proprietary virtual". A VPN that looks like a network card (TAP, ZeroTier) counts as local, on every platform. Each system reports interfaces in its own way, and no test sees a real VPN.

## Physical trials of a network change

A real machine with two network interfaces shows what loopback and namespaces cannot: what the system itself does with a socket when its network goes away. [`scripts/local-only-trial.py`](../../scripts/local-only-trial.py) records one such trial on Linux or macOS. It only reads. It writes the OS build, the route to the peer before and after, each interface's addresses, and each interface's state and byte counters ten times a second, to a JSON file. It captures no packet and changes no setting. It keeps the transfer's exit code, `reason` and `path`, and none of its arguments or other output, which may hold a token. The record holds the machine's local addresses: read it before you publish it.

### Status

| Platform | Leave the network (A) | Leave by a VPN that leads back (B) | Record |
| --- | --- | --- | --- |
| Linux | **unverified**: no physical trial recorded | **unverified**: no physical trial recorded | none |
| macOS | **unverified**: no physical trial recorded | **unverified**, and expected to leak about 100 ms of packets (see [What differs by platform](#what-differs-by-platform)) | none |

A counter record alone cannot verify a cell. On dedicated test machines, collect a synchronized, receiver-filtered capture on both interfaces covering the entire transfer and switch. Record the OS build, revision, policy, switch time, transfer result, hash check and packet counts for each interface. Keep raw captures private. Verify that the transfer was active before the switch and no PeerDrop packet used the disallowed interface. Retain the platform limits until this evidence is reviewed.

### Set up

- **Sender:** the Linux or macOS machine under test, with two interfaces. The *allowed* one is on the receiver's network, such as Ethernet `eth0` or `en0`. The *other* one is on a different network that cannot reach the receiver, such as Wi-Fi `wlan0` or `en1` on a phone hotspot. For B the other one is a VPN (`tun0`, `wg0`, `utun4`) whose server routes back to the receiver's network.
- **Receiver:** a second device on the allowed network, which runs `peerdrop serve --route-policy local_only` and approves the offer.
- **The same build on both**, of the revision under test: `cargo build --release -p peerdrop-cli`.
- **A quiet sender:** close other programs that use the network. The script subtracts the background it measures first, and allows `--slack` bytes (64 KiB) above it.
- A file large enough to take 20 seconds or more, so the change falls in the middle.

### Run

On the sender, for each of A and B (`ip -br link` or `ifconfig -l` names the interfaces):

```sh
python3 scripts/local-only-trial.py --peer RECEIVER_IP --allowed en0 --other en1 --other utun4 \
    --out docs/protocol/local-only-trials/macos-14.5-B.json -- \
    target/release/peerdrop send big --to b.link --protocol 2 --route-policy local_only --attempts 1
```

When it says *transfer started*, take the allowed interface away: unplug the cable, or turn the adapter off in the system settings. Leave the other one up. Then run `peerdrop retry` with the allowed interface back, and check that the file arrives once, with its hash.

### What a verdict shows

| Verdict | Meaning |
| --- | --- |
| `quiet_stop` | The allowed interface went down, the transfer ended with `no_route`, and the other interfaces sent no more than background and slack. |
| `quiet_completion` | The allowed interface went down, the command exited successfully, and the other interfaces sent no more than background and slack. |
| `above_baseline` | The other interfaces sent more than background and slack after the change. This includes unrelated traffic. |
| `no_switch` | The allowed interface was never seen down. Repeat. |
| `inconclusive` | A counter was missing, or the transfer ended another way. Repeat. |

These are screening results only. A quiet result means traffic stayed within an estimated background rate plus the configured allowance. Neither the source of those bytes nor the path of a completed transfer can be inferred from counters.

## What stays unproven

- Strict confinement during a physical network change on Linux and macOS: no [physical trial](#physical-trials-of-a-network-change) is recorded.
- Everything on the wire for macOS and Windows: that no packet leaves the network, and that a stranger gets no packet back. Only the Linux scripts capture packets, and they run by hand.
- That no router is asked to map a port, on any platform. Only the code says so; no capture looks for UPnP, NAT-PMP or PCP.
- That real VPN interfaces, as each system reports them, are left out. The unit tests feed addresses and interface kinds by hand.
- Two real devices on a real LAN, Wi-Fi changes, and a VPN that comes up or goes down. The trial procedure is written; no run is recorded. Loopback and the `PEERDROP_TEST_NETWORKS` file stand in for them.
- That Linux sockets are actually kept to their interface: the code refuses to start if it cannot set the options, but no test reads them back or captures a packet in CI.
- That the system stays silent after PeerDrop has closed. A packet that another device sends to the closed port may get an ICMP "port unreachable" from the system, by any route. It holds the start of that packet, and no program can stop it. The Linux scripts leave these out.
- Where mDNS packets go on a device whose default route is a VPN.
- The Python peer: it refuses `local_only`, so it promises none of the above.
