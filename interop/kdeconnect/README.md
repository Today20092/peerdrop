# The KDE Connect crate against the real program

`run.sh` starts KDE Connect 25.12.3 from Ubuntu 26.04 and the `files` example of
[`peerdrop-kdeconnect`](../../crates/peerdrop-kdeconnect/README.md) in two containers on a network of
their own. They find each other by broadcast, compare the code, refuse one pairing and make one,
exchange three generated files each way, refuse one file, and end the pairing. It needs Docker, prints
no code, and touches no KDE Connect of this computer.

```sh
cargo build --locked -p peerdrop-kdeconnect --example files
bash interop/kdeconnect/run.sh target/debug/examples/files
```

The `weekly` workflow runs it. Android is not in it: see
[#564](https://github.com/Today20092/peerdrop/issues/564) for the check with a phone.
