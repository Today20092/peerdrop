/**
 * Where v2 stands. From docs/roadmap.md and the GitHub issue states on
 * 18 December 2026. Update with the roadmap.
 */
export const asOf = "18 December 2026"

export type Group = {
  name: string
  issue: number
  done: string[]
  open: { title: string; issue: number; note: string; blocks: boolean }[]
}

export const groups: Group[] = [
  {
    name: "Compatibility",
    issue: 1,
    done: [
      "Standalone wire contract and schema",
      "Minimal transfer in Rust and Python",
      "Identity, features, limits and route policy",
      "Profile checks and the verification kit",
      "Universal invitation links",
    ],
    open: [],
  },
  {
    name: "Connection",
    issue: 2,
    done: [
      "Offline discovery on the local network",
      "Route policy enforced before dialling",
      "Private relays and address lookup",
      "Spoken codes and pairing (off by default)",
      "Per-peer grants and quotas",
      "Persistent multi-transfer connections",
      "Local-only guarantees on Linux, macOS and Windows",
    ],
    open: [
      {
        title: "Discovery without a router",
        issue: 19,
        note: "Wi-Fi Direct, BLE or Multipeer on phones. Post-v2.",
        blocks: false,
      },
    ],
  },
  {
    name: "Recovery",
    issue: 3,
    done: [
      "Recovery benchmark",
      "Resume across restarts",
      "Verified range repair",
      "Pause, cancel and retry items",
      "Lost receipts",
      "Network changes",
      "Mobile process death",
      "Browser downloads",
    ],
    open: [],
  },
  {
    name: "Trees and controls",
    issue: 4,
    done: [
      "250,000-item trees",
      "Safe name conflicts",
      "Optional metadata",
      "Streaming with limited storage",
      "Selected files and previews",
    ],
    open: [],
  },
  {
    name: "Performance",
    issue: 5,
    done: [
      "Compression, reuse and scheduling experiments",
      "QUIC flow control under delay and loss",
    ],
    open: [
      {
        title: "Real-network measurements",
        issue: 34,
        note: "LAN, WAN, lossy and relay benchmarks on real hardware.",
        blocks: true,
      },
    ],
  },
  {
    name: "Developer adoption",
    issue: 6,
    done: [
      "Skills and llms.txt",
      "Command guide",
      "Agent build trial",
      "Bindings guide",
    ],
    open: [
      {
        title: "Registry packages",
        issue: 41,
        note: "crates.io and installers. Package jobs pass; needs human review.",
        blocks: true,
      },
    ],
  },
  {
    name: "Release",
    issue: 7,
    done: [],
    open: [
      {
        title: "Validate the release candidate",
        issue: 44,
        note: "Conformance matrix on supported platforms, outside security review, owner sign-off.",
        blocks: true,
      },
      {
        title: "Publish the stable contract",
        issue: 45,
        note: "Freeze the specification and publish packages. Waft moves to v2 after this.",
        blocks: true,
      },
    ],
  },
]

export const blockers = [
  "An outside security review",
  "Measurements on real networks (#34)",
  "Packaged releases on crates.io (#41)",
  "A passing conformance matrix on every supported platform",
  "A frozen specification, migration notes and the owner's sign-off (#44, #45)",
]
