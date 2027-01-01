# PeerDrop in Python

A second implementation of [PeerDrop](../../docs/protocol/peerdrop-v1.md), written from the spec and its fixtures alone, without reading Waft's code. It proves that the spec is enough, and it is a short program to learn from. For real use, take the [`peerdrop` command](../../crates/peerdrop-cli) or the [Rust library](../../crates/peerdrop).

It needs [uv](https://docs.astral.sh/uv/) and nothing of Waft's. Run these here, in `interop/python`:

| Command                                         | What it does                                                                       |
| ----------------------------------------------- | ---------------------------------------------------------------------------------- |
| `uv run pytest`                                 | The fixtures and scenarios of the spec, and its own tests. About 4 minutes         |
| `uv run python live.py --peer PATH_TO_PEERDROP` | Real transfers with another program, both ways, with stops and restarts. Uses 1 GB |
| `uv run python live_v2.py --peer PATH_TO_PEERDROP` | The same for [version 2](../../docs/protocol/peerdrop-v2.md): transfers, refusals, cancels, broken streams and killed processes |
| `uv run python pair_matrix.py --peer PATH_TO_PEERDROP` | One small file and its receipt in each direction, with a [pair report](../../docs/protocol/compatibility/pairs.md) |
| `uv run python interruption_matrix.py --peer PATH_TO_PEERDROP` | Interrupted transfers and recovery in each direction, with a [pair report](../../docs/protocol/compatibility/pairs.md) |
| `uv run python live_tree.py --peer PATH_TO_PEERDROP` | A tree of more than 25,000 items over version 2, both ways. Not part of `scripts/check.py`: it takes minutes |
| `uv run python kit.py --role ROLE -- ADAPTER` | The [verification kit](../../docs/protocol/conformance.md#check-a-version-2-peer): checks any version 2 peer, and prints a JSON report |
| `uv run python exchange.py --help` | Files both ways between any other client and both our peers |
| `uv run python lan.py --help` | An experiment: send over the local network [without iroh](../../docs/protocol/extensions/lan-bindings.md) |
| `uv run python rtc.py --help` | An experiment: send to and from a [browser without a relay](../../docs/protocol/extensions/rtc-binding.md) |
| `uv run python -m peerdrop_py --help`           | Send, fetch and serve by hand                                                      |

`peerdrop_py/rules.py` has the messages and rules, with no network or disk. `peerdrop_py/peer.py` has the transfers. `peerdrop_py/v2/` has the baseline of version 2, one file for each part of its spec: a listening peer answers both versions, and `peerdrop_py.v2.send.push` sends. `../web/receive.html` is the web page that opens a link, and `tests/test_web_page.py` checks it in an installed Chromium browser, or is skipped if there is none. How to write a runner like `peerdrop_kit/script.py` for your own language: [Test your PeerDrop implementation](../../docs/protocol/conformance.md).

**Limits.** Ranges (§7.4) are asked for only for a file of at most 4 MiB, as hashing in pure Python is slow. Whether a stranger is on this network (§9.1) goes by the address of the path alone, as Python cannot list the networks of this device: a VPN other than Tailscale, or an address behind a router, looks local, and a neighbour reached only by a global IPv6 address looks like a stranger. A stranger from anywhere else is refused.

For v2 grants, `issue` accepts a fixed `peer` or `first_peer=True`, and an optional `max_total_bytes`. These restricted grants require a v2 proof. A pipe needs one free byte to start. The receiver counts its bytes in steps before writing them and returns any unused allowance when the pipe ends. Only one peer process may own a state directory.
