import { repoBlob } from "./site"

/**
 * Measured numbers the site quotes. Each one names its source file in the
 * repository. Change a number here only after its source changes.
 */
export type Measurement = {
  value: string
  unit?: string
  label: string
  detail: string
  source: { label: string; href: string }
}

const src = (file: string, label = file.split("/").pop() ?? file) => ({
  label,
  href: `${repoBlob}/${file}`,
})

export const headline: Measurement[] = [
  {
    value: "23.9",
    unit: "s",
    label: "for 1 GiB on a home network",
    detail:
      "A Windows 11 PC on Wi-Fi to a Linux PC on a cable, median of 3 (23.1 to 26.8 s). 27 December 2026.",
    source: src("docs/benchmarks/real-network.md"),
  },
  {
    value: "32",
    unit: "KiB",
    label: "sent again after a crash",
    detail:
      "Both peers killed halfway through a 50 GiB file, with one piece damaged. Only that piece and the one cut short crossed again. Loopback, 18 December 2026.",
    source: src("docs/benchmarks/recovery.md"),
  },
  {
    value: "250,000",
    label: "items in one transfer",
    detail:
      "The protocol's ceiling for one folder. 34.7 s of metadata work on one PC, 255 MiB peak heap. 14 December 2026.",
    source: src("docs/benchmarks/paging.md"),
  },
  {
    value: "~70",
    unit: "ms",
    label: "saved by a kept connection",
    detail: "A 1 KiB file: 102.1 ms cold, 31.3 ms warm, median of 30 trials.",
    source: src("docs/benchmarks/ttfb.md"),
  },
]

export type Row = {
  label: string
  value: string
  note: string
  source: { label: string; href: string }
}

export const throughput: Row[] = [
  {
    label: "1 GiB, LAN, to Linux",
    value: "23.9 s",
    note: "Windows 11 (Ryzen 9 3950X) on Wi-Fi to Linux (i5-4460) on a cable, local only, median of 3 (23.1 to 26.8 s). 27 December 2026.",
    source: src("docs/benchmarks/real-network.md"),
  },
  {
    label: "1 GiB, LAN, to Windows",
    value: "20.1 s",
    note: "The same two computers and day, the other way with fetch. Median of 3 (16.5 to 21.7 s).",
    source: src("docs/benchmarks/real-network.md"),
  },
  {
    label: "400 MiB over a long way",
    value: "5.8 s",
    note: "One file with a simulated round trip of 100 ms, in containers on one PC, median of 5. Was 23.3 s. 25 December 2026.",
    source: src("docs/benchmarks/long-distance.md"),
  },
  {
    label: "Direct, loopback",
    value: "about 120 MB/s",
    note: "Native to native, 32 MiB, one Windows 11 PC (Ryzen 9 3950X). 15 December 2026.",
    source: src("docs/benchmarks/browser-direct.md"),
  },
  {
    label: "Direct, LAN",
    value: "16 MiB in 204.8 to 229.0 ms",
    note: "Windows 11 on Wi-Fi to a Python peer on wired Linux, median of 6. 192 deliveries, all verified. 18 December 2026.",
    source: src("docs/benchmarks/transfer-performance.md"),
  },
  {
    label: "Direct, LAN to a phone",
    value: "48 MiB in 3.9 to 4.2 s",
    note: "Windows 11 to a Galaxy S25 Ultra, local only. Three runs, no baseline yet. 18 December 2026.",
    source: src("docs/benchmarks/android.md"),
  },
  {
    label: "Across two networks",
    value: "20 MiB in 11.2 s",
    note: "A Mac to a Windows 11 PC, automatic route, one run. It started on a relay and moved to direct paths. Other builds ran on the Mac. 21 December 2026.",
    source: src("docs/benchmarks/release-verification.md"),
  },
  {
    label: "Through a relay",
    value: "22 to 26 MB/s",
    note: "Native to native, 64 MiB, over a relay on the same Windows 11 PC. 15 December 2026.",
    source: src("docs/benchmarks/browser-direct.md"),
  },
  {
    label: "Into a web page",
    value: "5.9 MB/s median",
    note: "64 MiB into OPFS through a relay on the same Windows 11 PC, Chromium. The page is the limit here, not the relay. 15 December 2026.",
    source: src("docs/benchmarks/browser-direct.md"),
  },
]

/** Relays that a volunteer can run, against the public one. */
export const relays: Row[] = [
  {
    label: "Home relay, default limits",
    value: "1.91 MB/s",
    note: "64 MiB between two native peers on a hosted Linux runner, three runs. The relay ran on a home PC and held its limit of 2 MiB/s a device. A web page got 1.9 MB/s. 20 December 2026.",
    source: src("docs/benchmarks/relay.md"),
  },
  {
    label: "Public relay",
    value: "0.12 MB/s",
    note: "8 MiB in 72.5 s from the same runner on the same day. 64 MiB did not finish in 240 s, twice. A web page did not finish 64 MiB in 600 s.",
    source: src("docs/benchmarks/relay.md"),
  },
  {
    label: "Home relay, no limits",
    value: "9.3 to 10.9 MB/s",
    note: "iroh's test relay on the same home PC, 64 MiB, three runs from another hosted runner, over plain HTTP. 19 December 2026.",
    source: src("docs/benchmarks/relay.md"),
  },
  {
    label: "Cost of the relay itself",
    value: "61 to 78 MB/s",
    note: "peerdrop relay run without limits, loopback on a ten-year-old Linux PC (i5-4460), 64 MiB. 19 December 2026.",
    source: src("docs/benchmarks/relay.md"),
  },
]

export const latency: Row[] = [
  {
    label: "First file, new connection",
    value: "102.1 ms",
    note: "1 KiB, from the request to the receipt. One Windows 11 PC, 15 December 2026. Median of 30, p95 117.8 ms.",
    source: src("docs/benchmarks/ttfb.md"),
  },
  {
    label: "First file, kept connection",
    value: "31.3 ms",
    note: "1 KiB, from the request to the receipt. One Windows 11 PC, 15 December 2026. Median of 30, p95 47.3 ms.",
    source: src("docs/benchmarks/ttfb.md"),
  },
  {
    label: "Approval by an app or agent",
    value: "24.0 ms",
    note: "From asked to receiving, median of 20, one Windows PC, 18 December 2026. Was 308.2 ms.",
    source: src("docs/benchmarks/transfer-performance.md"),
  },
  {
    label: "Kept connection, Linux SSD",
    value: "39.3 to 39.7 ms",
    note: "1 KiB to the receipt, median of 40, two runs. Loopback on a Dell Inspiron 3847 (i5-4460), 18 December 2026. It took 88.0 to 88.5 ms before the network lookup was cached.",
    source: src("docs/benchmarks/ttfb.md"),
  },
  {
    label: "Pairing by link",
    value: "2.6 ms",
    note: "Median of 30, loopback on the same Dell, state in memory. By spoken code it takes 81.5 ms, was 162.7 ms. Pairing is off by default.",
    source: src("docs/benchmarks/pair.md"),
  },
]

export const scale: Row[] = [
  {
    label: "10,000 files of 1 KiB, LAN",
    value: "4.9 s to Linux, 19.7 s to Windows",
    note: "Windows 11 on Wi-Fi and Linux on a cable, median of 3 each way. Windows takes longer to write the files. 27 December 2026.",
    source: src("docs/benchmarks/real-network.md"),
  },
  {
    label: "10,000 files of 1 KiB",
    value: "about 25 s",
    note: "Loopback, one Windows 11 PC, SSD. About 0.6 ms per file beyond the disk. 15 December 2026.",
    source: src("docs/benchmarks/many.md"),
  },
  {
    label: "10,000 files of 1 KiB, Linux",
    value: "3.9 s",
    note: "Loopback, Dell Inspiron 3847 (i5-4460), SATA SSD. 18 December 2026. Another machine and system than the row above.",
    source: src("docs/benchmarks/many.md"),
  },
  {
    label: "10,000 files to a phone",
    value: "17.5 s",
    note: "Files of 4 bytes, Windows 11 to a Galaxy S25 Ultra over the LAN, one run. 18 December 2026.",
    source: src("docs/benchmarks/android.md"),
  },
  {
    label: "25,000-item folder",
    value: "2.1 s, 26 MiB",
    note: "Metadata work and peak heap. One Windows PC, unoptimised build, 14 December 2026.",
    source: src("docs/benchmarks/paging.md"),
  },
  {
    label: "250,000-item folder",
    value: "34.7 s, 255 MiB",
    note: "The most the protocol allows in one transfer. Same PC, build and day.",
    source: src("docs/benchmarks/paging.md"),
  },
]

export const recovery: Row[] = [
  {
    label: "Cut at 50%, no damage",
    value: "32 B again",
    note: "100 MiB file, both peers killed, one Windows PC, December 2026. Before resume existed: 50 MiB again.",
    source: src("docs/benchmarks/recovery.md"),
  },
  {
    label: "Cut at 50%, with damage",
    value: "32 KiB again",
    note: "Same file and PC, with verified ranges. Resuming from the end of the good part re-sends 50 MiB.",
    source: src("docs/benchmarks/recovery.md"),
  },
  {
    label: "50 GiB, killed at 25 GiB",
    value: "32 KiB again",
    note: "One piece damaged, loopback on one Windows PC. BLAKE3 matched, no second copy. Peak memory 44.1 MiB sender, 57.6 MiB receiver. 18 December 2026.",
    source: src("docs/benchmarks/recovery.md"),
  },
  {
    label: "50 GiB between two computers",
    value: "resumed both ways",
    note: "Both programs killed at about half, on a home network. SHA-256 matched, no second copy. 27 December 2026.",
    source: src("docs/benchmarks/real-network.md"),
  },
  {
    label: "Phone killed four times",
    value: "every retry resumed",
    note: "Galaxy S25 Ultra, Android 17. All hashes matched, no duplicate copies. 18 December 2026.",
    source: src("docs/benchmarks/android.md"),
  },
]

export const conformance = {
  run: "Rust and Python each passed all 927 checks on Windows and Linux with kit 1.1.0 at commit e8623c69. See the reports for the exact builds and contract hashes.",
  rust: { passed: 927, failed: 0, unsupported: 0 },
  python: { passed: 927, failed: 0, unsupported: 0 },
  source: src("docs/protocol/compatibility/README.md"),
}
