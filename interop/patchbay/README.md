# Two homes on one Linux runner

[Patchbay 0.8.0](https://docs.rs/patchbay/0.8.0/patchbay/) gives each home its own
IPv4 router and network namespace. A third network hosts `peerdrop relay run`
with a temporary certificate and UDP address discovery. Both peers use
`private_only` with just that relay. The enclosing namespace has no internet
route. The test logs only the sender's diagnostic trace and the checks.
Temporary homes, the token file and the generated data stay in the lab.

Run from the repository root on a disposable Linux machine with OpenSSL,
iproute2, nftables, conntrack and user namespaces. The two Cargo workspaces
have separate lockfiles.

```sh
cargo build --locked -p peerdrop-cli --bin peerdrop
cargo build --locked --manifest-path interop/patchbay/Cargo.toml
sudo unshare --net timeout 150 interop/patchbay/target/debug/peerdrop-lab home
```

| Case | Setup and expected path |
| --- | --- |
| `home` | Both routers keep the same mapping across destinations and filter by address and port. The final path must be direct (`public` in the trace). |
| `strict` | Both routers randomize ports by destination and filter by address and port. Only the relay may appear. |
| `no-relay` | Stop the relay after issuing the same kind of link as in `strict`. The send must time out or report no route before selecting a path or making an offer, and leave no delivered file. |
| `resume` | Kill a 16 MiB send near halfway. Retry immediately at 320 KiB/s with no network fault. Require a partial resume that stays direct past the 15 second path idle timeout. |
| `cut` | Block peer UDP in both directions for 17 seconds, leaving the relay reachable. |
| `burst` | Apply 10% bursty loss to sender traffic for 3 seconds, averaging five packets per burst. |
| `expire` | Delete the sender router's UDP mapping to the other router. A new mapping can reuse the port. |
| `move` | Move the sender's interface to a third home router. |
| `blocked` | Block outbound UDP on the sender's router from the start. Only the relay may appear. |

Every successful send also requires identical SHA-256 digests at both ends.
A trace reports which path the sender selected. It cannot tell how many
bytes each path carried.

For `cut`, `burst`, `expire` and `move`, kill a 16 MiB send near halfway.
Run `peerdrop retry` at 1 MiB/s and require a nonzero partial resume.
Inject the fault when the retry reports at least 2 MiB of progress with
the direct path selected, before `all_sent`.
Cap the local relay at 96 KiB/s per device so the file cannot
immediately finish there. Measure from each subsequent relay selection
to the next path change or the end of the trace. Report the longest
interval. If the trace ends on relay, recovery time is unknown.

## Trial results, 1 January 2027

Across the [baseline](https://github.com/Today20092/peerdrop/actions/runs/53154847173),
[first disruption run](https://github.com/Today20092/peerdrop/actions/runs/53155413934)
and [full repeat](https://github.com/Today20092/peerdrop/actions/runs/53155922016),
all six home sends went direct and all six strict sends stayed on relay.
Stopping the relay caused three timeouts and no delivery. Both UDP-blocked
sends used the relay. Every delivered file matched its SHA-256.

The [#386 trace](https://github.com/Today20092/peerdrop/issues/386#issuecomment-8284000329)
shows the symptom under a deliberate cut. The two relay stays lasted
44.776 and 44.780 seconds. Direct returned about 36.6 seconds after healing.
Neither bursty loss nor mapping expiry caused a fallback in two tries each.
Moving the sender once produced a 0.597-second relay stay. The cause of the
original Windows incident remains unknown.

**Keep it nightly.** The full repeat took 3 min 22 s on one Linux runner
with cached dependencies, excluding queue time. The forced cut alone took
about 65 s including setup. The existing route scripts miss this pair of
routers. The workflow stays manual for the trial.
