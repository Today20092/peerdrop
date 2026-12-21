# Tailcat and iroh on one Mac

First slice of [#97](https://github.com/Today20092/peerdrop/issues/97). The [table](results/mac.md) and [samples](results/mac.json) cover same-host transfers. This standalone Cargo workspace leaves PeerDrop's build and protocol unchanged.

## Reproduce

Run from the checkout root. The recorded host was an Apple M2 Max, macOS 27.2.1 arm64, Python 3.15.2, Go 1.27.5, rustc 1.94.0 and PeerDrop 0.1.0 at 80127dc3b8371a6493456c22b6541c9ed1f02adc. Use Python 3.11+ on macOS or Linux. The separate lockfile pins iroh 1.6.0 and Tokio 1.54.1.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
GOBIN="$HOME/go/bin" go install github.com/tailscale/tailcat/cmd/tailcat@v0.8.0
cargo build --locked --release -p peerdrop-cli
cargo build --locked --release --manifest-path experiments/tailcat/Cargo.toml --target-dir target
python3 experiments/tailcat/bench.py --out samples.json
python3 experiments/tailcat/report.py samples.json > samples.md
```

The report expects the full Mac matrix. For a smoke test add `--runs 1 --sizes 1` to bench.py. Select a subset with `--modes tailcat iroh`. Use a fresh output path. Each verified trial rewrites the running JSON array. An error aborts the run, so keep partial results separate. The listener has a 180 s deadline per trial.

## Method

One os.urandom buffer per size, reused across five rounds alternating forward and reverse order. Fresh processes and connections every trial, no warmup. The dialer sends. A separate Python listener checks the exact length and SHA-256 against the expected digest sent over the control pipe. The timer starts immediately before client launch, after listener readiness, address exchange and source preparation.

* **Tailcat pipe** uses [Tailcat v0.8.0](https://github.com/tailscale/tailcat/tree/v0.8.0) one-shot JSON listener and stdin/stdout client. The listener sets TS_DEBUG_TAILCAT_LOCAL_DERP=true for the built-in localhost bootstrap relay. No root, TUN or Tailscale changes. The CLI does not report the actual payload path here. It could stay on local DERP or switch to direct UDP.
* **Raw iroh** uses the Minimal preset, relay disabled, default QUIC settings, a single unidirectional stream, 64 KiB buffer and 127.0.0.1. No PeerDrop framing or window tuning.
* **Full PeerDrop** uses serve and send with --local, fresh temporary homes, a one-hour inbox grant, default transfer settings and sender trace. The CLI chooses among the host's own advertised addresses. The trace records an address class. Only raw iroh explicitly pins 127.0.0.1.

For both pipes, setup is time to a one-byte marker prepended to stdin. First byte is the next receiver stdout byte. They can arrive together. Setup includes process launch and data delivery, so it is an upper bound on handshake time. Completion includes EOF and streaming verification. For PeerDrop setup is the first sender path event relative to CLI trace start. First byte is the first observed nonempty extensionless staging file three levels under the fresh inbox, sampled about every millisecond. This includes buffering and can miss short transfers (null). Completion includes publication and an independent SHA-256 reread. The sender must also exit successfully before the sample is recorded. These observations cannot isolate wire-level handshake or packet arrival times.

MB/s divides payload bytes by verified elapsed seconds and 1,000,000. wait4 reports user plus system CPU and peak RSS for each endpoint process over its lifetime, including startup and shutdown. Python verification, control processes and SSH are excluded from resource counts. The transport tests omit durable storage. Compare the pipes with each other and read full-transfer cost separately.

## Two machines (prepared, untested on hardware)

Build both ends as above, with the remote checkout at ~/peerdrop. Use a trusted SSH alias with noninteractive SSH and SCP access. On the dialer, replace HOME_ALIAS and LISTENER_IPV4 with the SSH alias and a reachable listener IPv4, e.g. its tailnet address. Start small.

```sh
python3 experiments/tailcat/bench.py --role dial --ssh HOME_ALIAS --ip LISTENER_IPV4 --runs 1 --sizes 1 --out remote-smoke.json
```

The dialer prints and starts the following remote command via SSH for each sample. Its stdin and stdout carry private control messages. Never run it on a public terminal or log its output.

```sh
cd peerdrop && python3 experiments/tailcat/bench.py --role listen
```

SCP copies the temporary PeerDrop grant directly between files. Tailcat uses its normal DERP bootstrap remotely. Its ephemeral address appears in the client argument list, so use trusted hosts. Raw iroh needs UDP reachability to the ephemeral listener port. PeerDrop uses --local addresses from its grant, which may include VPN addresses. The IP argument selects only raw iroh's destination. A tailnet test does not establish direct WAN reachability.

Remote timing starts on receipt of the SSH start message to avoid cross-host clock subtraction. Control latency can bias it low. PeerDrop setup still uses its own trace. Remove the size and run overrides only when data budget permits. The full remote matrix sends 1,515 MiB before overhead. No remote measurements, tuned QUIC, NAT success rates or relay upgrades are included here.

## Manual handoff over an existing tailnet

This mode needs no SSH. Use trusted machines on the same tailnet with TCP access to the listener's ephemeral control port and UDP access for raw iroh. It does not change Tailscale or network settings. Both ends need Python 3.11+, tar, and the release builds above. On Linux x86_64 with Git, curl, a native Rust build environment and rustup installed, install Go under your account and build from a fresh checkout.

```sh
set -eu
umask 077
export PATH="$HOME/.cargo/bin:$HOME/.local/go1.27.5/go/bin:$PATH"
mkdir -p "$HOME/.local/go1.27.5"
cd "$HOME/.local/go1.27.5"
curl -fLO https://go.dev/dl/go1.27.5.linux-amd64.tar.gz
echo '174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91  go1.27.5.linux-amd64.tar.gz' | sha256sum -c -
tar -xzf go1.27.5.linux-amd64.tar.gz
GOBIN="$HOME/go/bin" go install github.com/tailscale/tailcat/cmd/tailcat@v0.8.0
rustup toolchain install 1.94.0 --profile minimal
cd "$HOME"
git clone --branch experiment/97-tailcat --single-branch https://github.com/Today20092/peerdrop.git peerdrop-97
cd peerdrop-97
cargo +1.94.0 build --locked --release -p peerdrop-cli
cargo +1.94.0 build --locked --release --manifest-path experiments/tailcat/Cargo.toml --target-dir target
python3 experiments/tailcat/bench.py --role listen --info-out "$HOME/bench97.info" --sizes 1 20 --runs 3
```

Wait for the ready message, leave the process running and privately transfer the new file to the Mac. The file is a 0600 tar bundle containing a session secret, endpoint addresses and inbox grants. Do not inspect, publish or commit it. On the Mac, from this checkout, with the received file at ~/bench97.info:

```sh
chmod 600 "$HOME/bench97.info"
python3 experiments/tailcat/bench.py --role dial --info-in "$HOME/bench97.info" --sizes 1 20 --runs 3 --out hotel-home.json
```

Delete both copies after use. Restart with a fresh bundle if interrupted. The listener uses the IPv4 from tailscale ip -4, or an explicit --ip. For local testing set TS_DEBUG_TAILCAT_LOCAL_DERP=true on both sides and pass --ip 127.0.0.1 to listen.

The 18 transfers send 189 MiB (198.2 MB) of payload before overhead and retransmissions. This is not a hard traffic cap. Use identical sizes, runs and modes on both sides. One file covers the whole plan by prestarting one receiver per sample (up to 30). Allow memory for all receivers. They wait up to an hour including startup. CPU includes their idle work. Tailcat uses normal DERP discovery remotely and may relay. The control socket binds to the tailnet address, relies on Tailscale for encryption and authenticates the dialer with the bundle secret. As with SSH, the start signal travels separately from payload, so network delay affects receiver timing. These results belong in a separate series from the Mac run.
