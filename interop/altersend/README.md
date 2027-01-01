# AlterSend join-code trial · 2027-01-01

[PeerDrop #561](https://github.com/Today20092/peerdrop/issues/561) asks whether Rust can
exchange one generated file with AlterSend. This unpublished crate has its own workspace.
The other peer is the **unmodified 2.2.0 source** running headless in Node with the
project's Vitest settings. The released desktop and phone apps remain untested.

**Recommendation — build a direct-only adapter if the home test below succeeds.**
The [Ubuntu 26.04 run](https://github.com/Today20092/peerdrop/actions/runs/53157799664/job/164611276332)
passed all five cases on one runner. There is no local blocker that requires a
peeroxide change. Reachability through home routers is still unknown.

| Case | Observed |
| --- | --- |
| AlterSend to Rust | Direct discovery, Noise, both code proofs, 65,553 bytes and matching SHA-256 |
| Rust to AlterSend | Same checks, plus drive acknowledgement and hash of the finished file |
| Different code | No connection in 8 seconds. This checks discovery only |
| Rust sends cancel | Worklet reported the supplied reason after 65,536 bytes, no final file |
| Worklet cuts socket | Disconnected after 65,536 bytes, no final file |
| Two home networks | No attempts yet |

The stripped x86-64 Linux executable was **4,422,328 bytes**. The runner removed
the **212,893,429-byte** target directory. `cargo tree --locked -e normal,build`
counted 69 dependency versions (nine direct). Compared with the default Linux
`peerdrop` library at `578d778e`, 41 name/version pairs and 17 crate names were
new. These counts compare independent lockfiles. The trial adds zero dependencies
to the workspace. The size of a linked adapter remains unknown.

## What ran

The [transfer worklet](https://github.com/denislupookov/altersend/tree/5b8acd38246445f2be03c8af815754d0f6de0eea/packages/core/src/worklet/transfer)
hosts or joins through `orchestrator.ts`. The test sets HyperDHT's exported bootstrap
list to the entry point of a five-node local network, disables file relays and leaves seeding
unconfigured. Rust dials with peeroxide 1.8.3 in both directions. The code goes over
standard input. Neither side needs the other's address or public key up front.

- `swarm.ts` calls hypercore-crypto 3.7.0 `discoveryKey`. Hash the bytes of
  `hypercore` with BLAKE2b-256 keyed by the 32 decoded bytes of the code.
- `peer-auth.ts` and `topic-auth.ts` bind each version 2 proof to the role, code,
  Noise handshake hash and other peer's nonce. `control-channel.ts` and
  `control-validation.ts` use protocol version 1 and length-prefixed JSON.
- `drive.ts` and [drive transport](https://github.com/denislupookov/altersend/blob/5b8acd38246445f2be03c8af815754d0f6de0eea/packages/drive/src/transport.ts)
  use the file ID on the drive channel. The SHA-256 comparison runs outside the
  protocol. The Rust receiver holds bytes in memory. An acknowledgement justifies
  at most `Received` under [the adapter rules](../../docs/bindings/adapter-crates.md).

## Repeat on one Linux host

From this directory with stable Rust, Node 24, npm, Git and Bash, run
`cargo build --locked --release`, then `bash run.sh`. The script fetches the pinned
Apache-2.0 source into a temporary directory and removes it on exit. Only this
test uses Node. In GitHub Actions the peers run in a network namespace with
loopback alone. Remove the trial's own build output with `cargo clean`.

## Two home networks (pending owner access)

1. Use two Linux machines on different home internet connections, without a shared
   LAN, VPN or port forwarding for the transfer. Use an existing trusted SSH alias
   `home-b` with a verified host key, key login and no terminal recording. Check
   `ssh -T -o BatchMode=yes home-b true` from A.
2. On B, build this same checkout as above. From this directory run
   `install -m 700 target/release/altersend-trial ~/altersend-trial` in a test
   account with that name free. A needs only the Node-side tools above.
3. On A, in this directory run `TRIAL_SSH=home-b bash run.sh`. SSH carries the
   fresh code to the Rust process and returns its digest. The peers use public
   HyperDHT discovery with AlterSend relays disabled, no seeder and no file
   traffic over SSH. Use only the generated data.
4. Repeat ten times, recording direct connections and matching SHA-256 results
   out of ten for each direction. Count timeouts as failures. Record setup
   failures separately. Remove the test executable on B and clean its trial build.
