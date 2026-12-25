# PeerDrop in Blood

An experiment on the branch `blood/protocol`: parts of [version 2](../../docs/protocol/peerdrop-v2.md) in [Blood](https://blood-lang.org), a new language with a model checker. Rust stays the version people use, and nothing here ships.

Blood is pre-alpha: it may change without notice, and nobody has audited its cryptography. This was written with 0.0.23.

| File | What it has |
| --- | --- |
| `data.blood` | The header of a data stream, and the check of a whole file (§7.1 to §7.3), without extensions |
| `main.blood` | Runs the shared fixtures, the same ones the Rust and Python peers use |
| `lanes_tests.blood` | A model of streams that share one connection window: a window of its own for each stream holds up nobody |

```sh
cd interop/blood
blood test    # everything
blood run     # the fixtures alone: 39 of 39 as written
```

## Rules

- Write from the specification. When Blood and Rust disagree, the fixtures decide.
- A change of a wire rule goes to `main` first, by the rules in `AGENTS.md`. Then merge `main` into this branch.
- A design is tried as a model here before it is written in Rust.

## Next

1. Control messages and their limits (`control-v2.json`, `limits-v2.json`).
2. Ranges and their proofs (`bao-v2.json`).
3. A model of pause, cancel and resume.
4. A peer that receives a file from the `peerdrop` command. It needs a way to use iroh from Blood, which is not looked into yet.

## Before it can leave this branch

- Blood has a stable release, and an audit of the cryptography that this uses.
- It passes every shared fixture, and `kit.py`, the check for any version 2 peer.
- It is at least as fast as Rust over the same links, on Windows, Linux, macOS and Android.
