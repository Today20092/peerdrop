export const repo = "https://github.com/Today20092/peerdrop"
export const repoBlob = `${repo}/blob/main`
export const repoTree = `${repo}/tree/main`

export const site = {
  name: "PeerDrop",
  tagline: "The open foundation for file sharing",
  description:
    "PeerDrop is an open protocol and Rust library that sends files directly between any two apps: encrypted, verified and resumable, with no account. Build your own file sharing on it.",
}

export type NavItem = { label: string; href: string }

export const nav: NavItem[] = [
  { label: "Why", href: "/why" },
  { label: "Features", href: "/features" },
  { label: "Performance", href: "/performance" },
  { label: "Agents", href: "/agents" },
  { label: "Docs", href: "/docs" },
  { label: "Status", href: "/status" },
]

export const footer: { title: string; links: NavItem[] }[] = [
  {
    title: "Project",
    links: [
      { label: "Why PeerDrop", href: "/why" },
      { label: "Features", href: "/features" },
      { label: "Performance", href: "/performance" },
      { label: "Security", href: "/security" },
      { label: "Status", href: "/status" },
    ],
  },
  {
    title: "Build",
    links: [
      { label: "Quick start", href: "/docs" },
      { label: "Implement a peer", href: "/docs/implement" },
      { label: "Specification", href: "/docs/spec" },
      { label: "Verification kit", href: "/docs/verification-kit" },
      { label: "For agents", href: "/agents" },
    ],
  },
  {
    title: "Source",
    links: [
      { label: "GitHub", href: repo },
      { label: "Report a bug", href: "/docs/report-a-bug" },
      { label: "llms.txt", href: "/llms.txt" },
    ],
  },
]
