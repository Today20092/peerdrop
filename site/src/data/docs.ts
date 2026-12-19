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
    description: "Every rule on the wire for PeerDrop v2. A draft until v2.0.",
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
    description: "Every v2 ticket, what it blocks and where it stands.",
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
