# How fast is a relay?

Bytes go through a relay when two devices find no direct way, and always for the web page. This page says how to measure a relay from outside, and what was measured. The reasons and sources are in the [research note](../research-volunteer-relays.md).

## The procedure

One machine outside the relay's network runs all steps, so that the figures compare:

| Step | What it measures | Time limit |
| --- | --- | --- |
| The command's relay on this machine | `peerdrop relay run` without limits, on loopback: what the relay itself costs | 120 s a run |
| iroh's relay on this machine | The page's own limit, with the relay that the tests use | 600 s |
| A plain download from the relay's host | The line, without a relay | 300 s a run |
| Two native peers through the relay elsewhere | 64 MiB three times, then 256 MiB | 600 s a run |
| The page through the relay elsewhere | 64 MiB three times in Chromium, into OPFS | 600 s |
| The public relay | 8 MiB, then 64 MiB twice, then the page | 240 s a run, 600 s for the page |

On the relay's machine:

```sh
peerdrop relay run --address IPV4 --insecure-http --no-port-mapping
```

Plain HTTP by address is enough to measure speed, and needs no name. A browser page that was loaded over HTTPS cannot use such a relay: see [below](#not-done-yet).

On the machine outside, after `cargo build --release -p peerdrop-cli` and `cargo build --release -p peerdrop-web --example web`:

```sh
RELAY=http://IPV4:7443/ scripts/relay-speed.sh          # native peers
RELAY=http://IPV4:7443/ scripts/relay-speed.sh --page   # and the page, which needs target/web
```

When `RELAY` is set, the script first runs `peerdrop relay check` on it and prints only whether it passed.

Without `RELAY` it measures loopback and the public relay only. `PLAIN` names a 64 MiB file on the relay's host for the plain download.

From a hosted runner, run the workflow [relay speed](../../.github/workflows/relay-speed.yml) by hand. It takes the relay from the secrets `RELAY_URL` and `RELAY_PLAIN_URL`, so a volunteer's address is not in a public log. The script prints no address either: it names each relay by its step.

## Results

Speeds are in MB/s (10^6 bytes), computed from the bytes and seconds that the tools print.

### 2026-12-19, a hosted runner (Linux) and a home line

The first run, before `peerdrop relay` existed: the home relay was iroh's test relay (`web relay`) on a ten-year-old PC behind fibre, over plain HTTP. A TCP connection from the runner to the home took 52 to 63 ms.

| Relay | Native, 64 MiB | Native, 256 MiB | Page receives |
| --- | --- | --- | --- |
| On the runner, iroh's test relay | 77.9, 78.4, 79.0 | not run | 10.3, 11.2, 11.5 |
| Home PC | 9.3, 9.6, 10.9 | 10.6 | 8.2, 8.5, 8.7 |
| Public, `use1-1.relay.n0.iroh.link` | not done in 240 s, three times | not run | not done in 600 s |

- The public relay carried 8 MiB in 67.9 s: 0.12 MB/s. From the home line, 8 MiB took 69.0 s through `use1-1` and 74.9 s through `usw1-1`: 0.12 and 0.11 MB/s.
- A plain download of 64 MiB from the home PC ran at 12.3, 9.0 and 6.9 MB/s: the relay cost nothing that this could show.

### 2026-12-19, evening, the home PC itself (Linux, i5-4460), with `scripts/relay-speed.sh`

The first run with `peerdrop relay`. Native peers only: the page was not measured.

| Relay | Native, 8 MiB | Native, 64 MiB |
| --- | --- | --- |
| `peerdrop relay run` on the same machine, no limits | not run | 60.9, 77.0, 77.5; an earlier run 62.7, 72.0, 78.1 |
| Public, `use1-1.relay.n0.iroh.link` | 0.12 (69.7 s; an hour before, 69.6 s) | not done in 240 s, twice |

- **The command's relay costs little.** Its own hop for the total rate and the data cap sits in front of iroh's relay, and 64 MiB still pass at 61 to 78 MB/s on a ten-year-old processor. iroh's test relay alone gave 78 to 79 MB/s on a hosted runner, which is another machine, so the two do not compare exactly.
- **The count is right.** After three runs of 64 MiB the relay had counted 424,287,515 bytes: each byte once in and once out is 402,653,184, and the rest is the protocol around it.
- **The public relay's rate holds.** 0.12 MB/s again, the fourth and fifth time on this day, from the same home line. A TCP connection to it took 42 to 61 ms.

### 2026-12-20, a hosted runner (Linux) and a home relay with a name and a trusted certificate

The first run of the workflow, and the first with a relay that anyone could use: `peerdrop relay run --name NAME --cert FILE --cert-key FILE --announce` on the same home PC, port 7443, with the limits it has when nobody sets them (2 MiB/s a device, 4 MiB/s in all, 100 GiB a month). The certificate is from Let's Encrypt, proved by DNS, because ports 80 and 443 of that home go to another machine. The port answered from four countries in 0.14 to 0.34 s.

| Relay | Native, 64 MiB | Native, 256 MiB | Page receives, 64 MiB |
| --- | --- | --- | --- |
| `peerdrop relay run` on the runner, no limits | 53.6, 54.8, 58.1 | not run | 5.5, 5.7, 5.8 |
| iroh's test relay on the runner | not run | not run | 5.8, 6.0, 6.1 |
| Home PC, `peerdrop relay`, default limits, TLS | 1.91, 1.91, 1.91 | 1.92 | 1.9, 1.9, 1.9 |
| Public, `use1-1.relay.n0.iroh.link` | not done in 240 s, twice | not run | not done in 600 s |

- **`peerdrop relay check URL` from the runner said `ok`.** The runner reached the relay by its name, with a certificate from the usual authorities, and got the key and the address that the relay's entry names.
- **The limit is the speed.** 64 MiB took 35.1 s three times and 256 MiB took 139.7 s: 1.91 MB/s is 1.82 MiB/s, under the 2 MiB/s that a device gets. The same line gave 9 to 11 MB/s without a limit the day before, so the limit holds and the line has room for it.
- **The page gets the same.** Chromium opened `wss://` to the relay with no exception for its certificate, and received at 1.9 MB/s. The page itself came from `localhost` on the runner, not from an HTTPS site.
- **A volunteer's default is 16 times the public relay.** The public relay carried 8 MiB in 72.5 s again: 0.12 MB/s.
- **The relay counted 1,909,598,652 bytes** for 832 MiB of files, each byte once in and once out (1,744,830,464) and the protocol around it.
- **The page on the runner was slower than a day before** (5.5 to 6.1 MB/s on loopback, against 10.3 to 11.5), with both relays alike: another runner, not the relay.

### 2026-12-30, two homes and the public relay

`web relay-speed` with 8 MiB, on a Windows PC in each of two homes. Both peers of a run were on the same PC. The runs in the two homes were at different times of the afternoon.

| From | Connect to `use1-1` | 8 MiB | Speed |
| --- | ---: | ---: | ---: |
| First home | 67 ms | 186.6, 190.2 s | 0.045, 0.044 MB/s |
| Second home | 65 ms | 196.3, 206.0 s | 0.043, 0.041 MB/s |

- **The 0.11 to 0.12 MB/s of 19 and 20 December did not hold.** Both homes got a little over a third of it.
- **The whole command between the two homes, over the public relay alone, was as slow:** see [long-distance.md](long-distance.md#between-two-homes-over-the-public-relay-alone).

### Limits in three isolated Linux networks, 28 December 2026

At `983a05cf` two commands with no direct route used a named TLS relay under `private_only`. All three sends saved the same number of bytes, 1,048,579, and matched their generated inputs. We set one limit at a time.

| Limit | Time to receipt |
| --- | ---: |
| None | 1.040 s |
| 128 KiB/s per device | 8.423 s |
| 256 KiB/s total | 7.602 s |

The total includes both legs. These are single runs on one computer, including startup.

With a 512 KiB daily cap the first send ended `unconfirmed` and left no complete file. A new 4 KiB send timed out both before and after a clean relay restart. Both status readings showed 535,267 bytes, zero remaining and no forwarding. The [relay](../../crates/peerdrop/src/relay_server/front.rs) counts a read of up to 16 KiB before it decides whether to forward it. The counter can therefore exceed the cap.

In a separate run at `8e5e5285`, the relay reached 538,192 bytes against the same 512 KiB cap. A 4 KiB send timed out and saved nothing. The counter survived a clean restart and another 4 KiB send also timed out. At midnight UTC on 29 December 2026 the running relay returned to zero bytes used and 524,288 available. A new 32 KiB send arrived through the relay and matched the source. The clock ran normally throughout the test.

For a separate test of the command choosing and changing volunteers, see [two volunteers](relay-candidates.md#the-command-with-two-volunteers-28-december-2026). That test used a local seed and a temporary certificate authority. A public trial between two networks remains open.

## What a volunteer can offer

| The volunteer has | Works for | How |
| --- | --- | --- |
| A domain name, and port 443 of the home's address free | Every device and the web page | `--name NAME`: Let's Encrypt, by TLS-ALPN-01 on port 443 |
| A domain name, but ports 80 and 443 go to another machine | Every device and the web page | A certificate from an ACME client that proves the name by DNS (DNS-01), then `--name NAME --cert FILE --cert-key FILE` on any port. Let's Encrypt's two other proofs need port 80 or 443 |
| No domain name | The volunteer's own devices | `--address IPV4 --cert FILE --cert-key FILE`, and `--relay` with `--ca` on each device. Such a relay is never listed: an entry of the list names a relay by a name |
| A provider that shares one address among customers (`carrier_nat`) | Nothing | Nothing outside reaches the machine |

**Devices in the relay's own home.** Many routers do not lead the home's public address back inside. A device at home then cannot reach the home relay by its public name. Two devices in one home rarely need it: they find each other directly. A device at home that talks to one outside still needs a relay, and takes another one. To use the home relay from inside, give the router a local DNS record for the name that leads to the relay's local address.

## Not done yet

- **The page from an HTTPS site through a public volunteer relay.** An [isolated test on one machine](../protocol/compatibility/pairs.md#web-page-over-a-volunteer-relay) passed in both directions. On a public relay with a trusted certificate, the page itself was loaded from `localhost`.
- **The relay's own Let's Encrypt (`--name` alone).** It needs port 443 of the home's address, which the home that was measured gives to another machine.
- **A whole transfer from the command through a relay it found in the list**, between two networks.
- **Let's Encrypt for an IP address.** Whether iroh's ACME client can get one is not tested.
- **A volunteer relay from a second home.** The second home has measured only the public relay.
- **A second router** for the finding that a home's public address does not lead back inside. The second home was not tested: it needs a port that its router forwards, which is a change there.
