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
    value: "~120",
    unit: "MB/s",
    label: "direct, one PC",
    detail:
      "Native to native over loopback, 32 MiB. One Windows 11 PC, not a network.",
    source: src("docs/benchmarks/browser-direct.md"),
  },
  {
    value: "32",
    unit: "KiB",
    label: "sent again after a crash",
    detail:
      "Both peers killed halfway through a 50 GiB file, with one piece damaged. Only that piece crossed again.",
    source: src("docs/benchmarks/recovery.md"),
  },
  {
    value: "250,000",
    label: "items in one transfer",
    detail:
      "The protocol's ceiling for one folder. 34.7 s of metadata work on one PC, 255 MiB peak heap.",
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
    label: "Direct, loopback",
    value: "about 120 MB/s",
    note: "Native to native, 32 MiB, one Windows 11 PC (Ryzen 9 3950X).",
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
    note: "Windows 11 to a Galaxy S25 Ultra, local only. Three runs, no baseline yet.",
    source: src("docs/benchmarks/android.md"),
  },
  {
    label: "Through a relay",
    value: "22 to 26 MB/s",
    note: "Native to native over a relay on the same PC.",
    source: src("docs/benchmarks/browser-direct.md"),
  },
  {
    label: "Into a web page",
    value: "5.9 MB/s median",
    note: "64 MiB into OPFS through a relay, Chromium. The page is the limit, not the relay.",
    source: src("docs/benchmarks/browser-direct.md"),
  },
]

export const latency: Row[] = [
  {
    label: "First file, new connection",
    value: "102.1 ms",
    note: "1 KiB, median of 30. p95 117.8 ms.",
    source: src("docs/benchmarks/ttfb.md"),
  },
  {
    label: "First file, kept connection",
    value: "31.3 ms",
    note: "1 KiB, median of 30. p95 47.3 ms.",
    source: src("docs/benchmarks/ttfb.md"),
  },
  {
    label: "Approval by an app or agent",
    value: "24.0 ms",
    note: "From asked to receiving, median. Was 308.2 ms.",
    source: src("docs/benchmarks/transfer-performance.md"),
  },
]

export const scale: Row[] = [
  {
    label: "10,000 files of 1 KiB",
    value: "about 25 s",
    note: "Loopback, one PC, SSD. About 0.6 ms per file beyond the disk.",
    source: src("docs/benchmarks/many.md"),
  },
  {
    label: "10,000 files to a phone",
    value: "17.5 s",
    note: "Windows 11 to a Galaxy S25 Ultra over the LAN.",
    source: src("docs/benchmarks/android.md"),
  },
  {
    label: "25,000-item folder",
    value: "2.1 s, 26 MiB",
    note: "Metadata work and peak heap, unoptimised build.",
    source: src("docs/benchmarks/paging.md"),
  },
  {
    label: "250,000-item folder",
    value: "34.7 s, 255 MiB",
    note: "The most the protocol allows in one transfer.",
    source: src("docs/benchmarks/paging.md"),
  },
]

export const recovery: Row[] = [
  {
    label: "Cut at 50%, no damage",
    value: "32 B again",
    note: "100 MiB file, both peers killed. Before resume existed: 50 MiB again.",
    source: src("docs/benchmarks/recovery.md"),
  },
  {
    label: "Cut at 50%, with damage",
    value: "32 KiB again",
    note: "With verified ranges. Resuming from the end of the good part re-sends 50 MiB.",
    source: src("docs/benchmarks/recovery.md"),
  },
  {
    label: "50 GiB, killed at 25 GiB",
    value: "32 KiB again",
    note: "One piece damaged. BLAKE3 matched, no second copy. Peak memory 44.1 MiB sender, 57.6 MiB receiver.",
    source: src("docs/benchmarks/recovery.md"),
  },
  {
    label: "Phone killed four times",
    value: "every retry resumed",
    note: "Galaxy S25 Ultra, Android 17. All hashes matched, no duplicate copies.",
    source: src("docs/benchmarks/android.md"),
  },
]

export const conformance = {
  rust: { passed: 780, failed: 0, unsupported: 2 },
  python: { passed: 782, failed: 0, unsupported: 0 },
  source: src("docs/protocol/compatibility/README.md"),
}
