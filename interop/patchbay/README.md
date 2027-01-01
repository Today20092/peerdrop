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

| Case | What the sender must report |
| --- | --- |
| `home` | Both routers keep the same mapping across destinations and filter by address and port. The final path must be direct (`public` in the trace). |
| `strict` | Both routers randomize ports by destination and filter by address and port. Only the relay may appear. |
| `no-relay` | Stop the relay after issuing the same kind of link as in `strict`. The send must fail and leave no delivered file. |

Every successful send also requires identical SHA-256 digests at both ends.
A trace reports which path the sender selected. It cannot tell how many
bytes each path carried.
