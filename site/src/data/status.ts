/**
 * Where v2 stands, one line for each ticket on the map. From docs/roadmap.md and the GitHub issue states on
 * 28 December 2026. Update with the roadmap.
 */
export const asOf = "28 December 2026"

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
      "Measurements on a home network, a phone and a relay",
      "Shared disk syncs for small files, and batching (off by default)",
      "Scheduling and rate limits",
      "Compression (off by default)",
      "Reuse of earlier content (off by default)",
      "Cold and warm time to first byte",
      "Speed check on every pull request",
    ],
    open: [
      {
        title: "Repeat measurements over longer distances",
        issue: 293,
        note: "Only single runs have crossed the internet. Repeat them over real long-distance connections and compare them with the simulations.",
        blocks: false,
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
      "Both crates ready for a registry (nothing is published yet)",
    ],
    open: [],
  },
  {
    name: "Release",
    issue: 7,
    done: [],
    open: [
      {
        title: "Validate the release candidate",
        issue: 44,
        note: "One last full check of the exact version on the supported systems. Two AI security reviews are done.",
        blocks: true,
      },
      {
        title: "Publish the stable contract",
        issue: 45,
        note: "Freeze the specification and publish the packages, once the owner says yes.",
        blocks: true,
      },
      {
        title: "Test on more devices",
        issue: 277,
        note: "Two Android phones together, a phone hotspot, and a download that stops on a phone and goes on. Listed as not tested until done.",
        blocks: false,
      },
    ],
  },
]

export const blockers = [
  "A correct specification, documentation and website",
  "The last full check of the exact version (#44)",
  "The owner's yes to freeze and publish (#45)",
]
