/**
 * Pages under /docs that come from Markdown files in the repository.
 * The file stays the single source: the site renders it and rewrites its
 * links. Links to files not listed here go to GitHub.
 */
export type DocSource = {
  slug: string
  source: string
  group: DocGroup
  /** Shown in the sidebar; defaults to the file's first heading. */
  label?: string
  description: string
}

export const docGroups = [
  "Start",
  "Build a peer",
  "Specification",
  "Agents",
  "Project",
] as const
export type DocGroup = (typeof docGroups)[number]

export const docSources: DocSource[] = [
  {
    slug: "commands",
    source: "docs/commands.md",
    group: "Start",
    label: "The peerdrop command",
    description:
      "Install the command, then send, fetch, receive, resume and cancel.",
  },
  {
    slug: "first-transfer",
    source: "docs/protocol/minimal-v2.md",
    group: "Start",
    label: "First verified transfer",
    description:
      "Move a file, put a peer into an app or write your own peer. Each job has a prompt for an agent, commands for a terminal and a check.",
  },
  {
    slug: "rust",
    source: "crates/peerdrop/README.md",
    group: "Start",
    label: "Rust library",
    description: "Add transfers to a Rust program with the peerdrop crate.",
  },
  {
    slug: "other-languages",
    source: "docs/bindings.md",
    group: "Start",
    label: "Other languages",
    description: "WebAssembly, UniFFI or a C ABI around the Rust library.",
  },
  {
    slug: "support",
    source: "docs/support.md",
    group: "Start",
    label: "What version 2.0 supports",
    description:
      "Systems, browsers and peers with their proof, what is not part of 2.0, and known limits.",
  },
  {
    slug: "implement",
    source: "skills/implement-peerdrop/SKILL.md",
    group: "Build a peer",
    label: "Implement PeerDrop",
    description:
      "The steps to build PeerDrop v2 into an app, in any language, each with its check.",
  },
  {
    slug: "verification-kit",
    source: "docs/protocol/conformance.md",
    group: "Build a peer",
    label: "Verification kit",
    description: "One command that checks a peer and says what to fix.",
  },
  {
    slug: "rules-by-role",
    source: "docs/protocol/conformance/rules-v2.md",
    group: "Build a peer",
    label: "Rules by role",
    description: "What each kind of peer must, may and need not do.",
  },
  {
    slug: "packages",
    source: "docs/bindings/packages.md",
    group: "Build a peer",
    label: "Local packages",
    description:
      "Install the Rust and Python packages in a clean directory and exchange files on loopback.",
  },
  {
    slug: "stdio",
    source: "docs/bindings/stdio.md",
    group: "Build a peer",
    label: "Local IPC",
    description: "Drive the command from a host program over a private pipe.",
  },
  {
    slug: "interoperability",
    source: "docs/protocol/compatibility/dashboard.md",
    group: "Build a peer",
    label: "Interoperability dashboard",
    description:
      "Check versions, tested peer pairs, storage guarantees and open manual checks.",
  },
  {
    slug: "directory",
    source: "docs/protocol/compatibility/directory.md",
    group: "Build a peer",
    label: "How to assess a report",
    description:
      "Search the implementation directory and verify the scope of a result.",
  },
  {
    slug: "compatibility",
    source: "docs/protocol/compatibility/README.md",
    group: "Build a peer",
    label: "Compatibility reports",
    description:
      "What each peer in the repository passes, and what it does not show.",
  },
  {
    slug: "spec",
    source: "docs/protocol/peerdrop-v2.md",
    group: "Specification",
    label: "Specification",
    description:
      "In version 2 the baseline and seven capabilities are stable. Experiments may change.",
  },
  {
    slug: "versioning",
    source: "docs/versioning.md",
    group: "Specification",
    label: "Versions",
    description: "What is stable, what may change, and how versions meet.",
  },
  {
    slug: "extensions",
    source: "docs/extensions.md",
    group: "Specification",
    label: "Extensions",
    description: "How an x- capability becomes part of PeerDrop.",
  },
  {
    slug: "x-webrtc",
    source: "docs/protocol/extensions/x-webrtc.md",
    group: "Specification",
    label: "Design: x-webrtc",
    description:
      "Draft design for direct WebRTC between a browser and a peer. Not built.",
  },
  {
    slug: "x-striped",
    source: "docs/protocol/extensions/x-striped.md",
    group: "Specification",
    label: "Design: x-striped",
    description:
      "Draft design for one large file over several streams. Not built.",
  },
  {
    slug: "x-content-reuse",
    source: "docs/protocol/extensions/x-content-reuse.md",
    group: "Specification",
    label: "Design: x-content-reuse",
    description:
      "Draft design for a hint that finds changed parts in one round trip. Not built.",
  },
  {
    slug: "lan-bindings",
    source: "docs/protocol/extensions/lan-bindings.md",
    group: "Specification",
    label: "Design: local connections without iroh",
    description:
      "Draft design for QUIC, or TLS over TCP, on the local network. An experiment, off by default.",
  },
  {
    slug: "rtc-binding",
    source: "docs/protocol/extensions/rtc-binding.md",
    group: "Specification",
    label: "Design: straight from the browser",
    description:
      "Draft design for a browser that connects over WebRTC, without a relay. An experiment, off by default.",
  },
  {
    slug: "agent-skill",
    source: "crates/peerdrop-cli/skill/SKILL.md",
    group: "Agents",
    label: "Skill for the command",
    description:
      "The agent skill for sending, fetching and receiving with peerdrop.",
  },
  {
    slug: "agent-trials",
    source: "docs/protocol/agent-trials.md",
    group: "Agents",
    label: "Agent trials",
    description: "Can an agent use peerdrop? What the trials showed.",
  },
  {
    slug: "agent-build-trial",
    source: "docs/protocol/agent-build-trial.md",
    group: "Agents",
    label: "Agent build trial",
    description: "Can an agent build a peer from the documents alone?",
  },
  {
    slug: "roadmap",
    source: "docs/roadmap.md",
    group: "Project",
    label: "Work map",
    description: "Every v2 ticket and where it stands.",
  },
  {
    slug: "transfer-performance",
    source: "docs/benchmarks/transfer-performance.md",
    group: "Project",
    label: "Save bytes and time",
    description:
      "Which transfer mode to choose, with direct LAN and loopback results.",
  },
  {
    slug: "relay-speed",
    source: "docs/benchmarks/relay.md",
    group: "Project",
    label: "Relay speed",
    description:
      "How fast home and public relays are, and what a volunteer can offer.",
  },
  {
    slug: "recovery",
    source: "docs/benchmarks/recovery.md",
    group: "Project",
    label: "Recovery",
    description: "What an interrupted transfer sends and reads again.",
  },
  {
    slug: "browser-limits",
    source: "docs/benchmarks/browser-direct.md",
    group: "Project",
    label: "Browser limits",
    description:
      "Why a web page uses a relay, and where its receiving time goes.",
  },
  {
    slug: "threat-model",
    source: "docs/threat-model.md",
    group: "Project",
    label: "Threat model",
    description:
      "Who can see a transfer, what a receipt proves and where secrets live.",
  },
  {
    slug: "security-policy",
    source: "SECURITY.md",
    group: "Project",
    label: "Security policy",
    description: "How to report a vulnerability and what is in scope.",
  },
  {
    slug: "report-a-bug",
    source: "docs/report-a-bug.md",
    group: "Project",
    label: "Report a bug",
    description: "What to include, and how to get a safe diagnostic trace.",
  },
]
