/**
 * Where v2 stands, one line for each ticket on the map. From docs/roadmap.md and the GitHub issue states on
 * 25 December 2026. Update with the roadmap.
 */
export const asOf = "25 December 2026"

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
      "Spoken codes (off by default)",
      "Pairing (off by default)",
      "Per-peer grants and quotas",
      "Persistent multi-transfer connections",
      "Local-only tests on Linux, macOS and Windows, with stated limits",
      "Direct browser feasibility (tested, building it is deferred)",
      "Signed list of volunteer relays (experiment, off by default)",
    ],
    open: [
      {
        title: "Discovery without a router",
        issue: 19,
        note: "Wi-Fi Direct, BLE or Multipeer on phones.",
        blocks: false,
      },
      {
        title: "Run a volunteer relay",
        issue: 106,
        note: "The peerdrop relay command is built. Its own Let's Encrypt certificate and the router port mapping are not yet shown to work.",
        blocks: false,
      },
      {
        title: "Use volunteer relays",
        issue: 108,
        note: "Built, off by default. A whole transfer between two networks through a listed relay is still to be shown.",
        blocks: false,
      },
      {
        title: "Measure volunteer relays",
        issue: 109,
        note: "Measured from hosted runners through one home. A second home and a page from an HTTPS site are missing.",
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
      "Shared disk syncs for small files, and batching (off by default)",
      "Scheduling and rate limits",
      "Compression (off by default)",
      "Reuse of earlier content (off by default)",
      "Cold and warm time to first byte",
      "Speed check on every pull request",
    ],
    open: [
      {
        title: "Real-network measurements",
        issue: 34,
        note: "LAN, WAN, lossy and relay benchmarks on real hardware. First LAN, phone and relay results exist.",
        blocks: true,
      },
    ],
  },
  {
    name: "Developer adoption",
    issue: 6,
    done: [
      "Command, agent skills and safe diagnostics for v2",
      "Install outside the repository",
      "A peer built by a fresh agent",
      "Extension process, security policy and compatibility reports",
    ],
    open: [
      {
        title: "Registry packages",
        issue: 41,
        note: "Both crates package and verify together. The command has preview downloads on GitHub. Nothing is on crates.io yet; needs human review.",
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
