/**
 * The ways into an app, shown on /build, on the home page and in /build.md.
 * Sources: docs/bindings.md, docs/commands.md, crates/peerdrop/README.md,
 * interop/web/README.md, docs/benchmarks/android.md and
 * docs/benchmarks/relay.md.
 */
import { repo, repoTree, siteUrl } from "./site"

export type Route = {
  /** Anchor on /build. */
  id: string
  /** What the reader is building. */
  building: string
  /** What to take, in a few words. */
  take: string
  why: string
  /** 1 to 4: how much of the work is yours. */
  effort: 1 | 2 | 3 | 4
  work: string
  limits: string[]
  links: { label: string; href: string }[]
}

export const effortLabel = {
  1: "Least work",
  2: "Some work",
  3: "More work",
  4: "Most work",
} as const

export const routes: Route[] = [
  {
    id: "command",
    building: "A script, server or desktop app that can start a program",
    take: "Run the peerdrop command",
    why: "It works from Electron, Node, Python, Go, C# or a shell. Each command prints one JSON object, and your code reads its fields.",
    effort: 1,
    work: "Start a program and read its JSON. You write no protocol code.",
    limits: [
      "You ship the program with your app. Take the archive of each system from the releases. They are not signed.",
      "Not for a web page or an iOS app, which cannot start a program.",
      "Each command makes a new connection. To keep one open for many jobs, use the Rust library.",
    ],
    links: [
      { label: "Command guide", href: "/docs/commands" },
      { label: "Skill for the command", href: "/docs/agent-skill" },
    ],
  },
  {
    id: "rust",
    building: "A Rust app",
    take: "Link the Rust library",
    why: "The same engine as the command, inside your program. It can keep a connection open and receive through your own code.",
    effort: 2,
    work: "Add a Git dependency, call async functions on Tokio, and decide what your app does with each result.",
    limits: [
      "It is not on crates.io. The API may still change, so pin the commit you tested.",
      "Needs Rust 1.92 or later and a C compiler.",
    ],
    links: [
      { label: "Rust library", href: "/docs/rust" },
      {
        label: "Example that sends and fetches",
        href: `${repo}/blob/main/crates/peerdrop/examples/swap.rs`,
      },
    ],
  },
  {
    id: "web",
    building: "A web page",
    take: "The Rust library as WebAssembly",
    why: "Start from the page in the repository. It already sends and receives in a browser, and its engine is the Rust library.",
    effort: 3,
    work: "Build the WebAssembly yourself, then adapt the worker, the storage and the interface to your page.",
    limits: [
      "Every connection goes through a relay, which cannot read the files. A direct-only or local-only transfer is refused.",
      "Speed depends on the relay. Through one on the same PC, a page received about 6 MB/s (15 December 2026). n0's public relay carried 0.12 MB/s between two native peers, and a page did not finish 64 MiB through it in 600 s (20 December 2026). Run your own relay.",
      "There is no npm package.",
      "In Chromium no check failed, but some need a person to judge. Firefox had only a sample of the checks. Safari is not supported, and nobody has tried a phone browser.",
    ],
    links: [
      { label: "Web page peer", href: `${repoTree}/interop/web` },
      { label: "Browser notes", href: "/docs/other-languages#browsers" },
      { label: "Run a relay", href: "/docs/commands#run-a-relay-for-others" },
    ],
  },
  {
    id: "mobile",
    building: "An Android or iOS app, or a Kotlin or Swift desktop app",
    take: "Wrap the Rust library with UniFFI",
    why: "You write a small Rust crate with a few large calls, and UniFFI generates the Kotlin or Swift side.",
    effort: 3,
    work: "Write and maintain the wrapper crate, and build it for each platform you ship.",
    limits: [
      "No wrapper, Maven package or Swift package is published.",
      "Not supported on iPhone and iPad: nobody has tried it there.",
      "On Android the command was tested on one phone and an emulator. Two phones with each other are not tested.",
      "On Android, set up the app context before the first connection.",
    ],
    links: [
      {
        label: "UniFFI notes",
        href: "/docs/other-languages#mobile-and-desktop-with-uniffi",
      },
      { label: "What is supported", href: "/docs/support" },
    ],
  },
  {
    id: "c",
    building: "A C or C++ app, or a language UniFFI does not cover",
    take: "Put the Rust library behind a C ABI",
    why: "If the app may start a program, the command is far less work. Take this route when the transfer must run inside your process.",
    effort: 3,
    work: "Write the C functions in Rust, generate the header with cbindgen, and own the rules for memory, errors and events.",
    limits: ["No header or prebuilt library exists yet."],
    links: [{ label: "C ABI notes", href: "/docs/other-languages#a-c-abi" }],
  },
  {
    id: "peer",
    building: "Your own peer, in any language, with no Rust of your own",
    take: "Implement the specification",
    why: "Start with the smallest peer, one that sends or receives one file. The verification kit plays the other side and says what to fix.",
    effort: 4,
    work: "Write the messages, the checks and the storage on iroh bindings for your language, then pass the kit.",
    limits: [
      "Version 2 is a draft, and its rules may still change. Note the commit you build from.",
      "Your language needs iroh bindings, or another transport that meets the specification.",
    ],
    links: [
      { label: "Implement a peer, step by step", href: "/docs/implement" },
      { label: "Verification kit", href: "/docs/verification-kit" },
    ],
  },
]

export const unpublished =
  "Nothing is published on crates.io, npm, PyPI, Maven or as a Swift package. The npm package named peerdrop is another project. Take the command from the GitHub releases, and the Rust library from the Git repository. The Rust API may still change, so pin the commit you tested."

/** What a job that runs by itself must know. Folded on /build, in full in /build.md. */
export const jobNotes: { title: string; body: string }[] = [
  {
    title: "The receiver must be running",
    body: "`peerdrop serve` has to run when the sender runs. With the receiver off, one attempt took 96 s, so the loop in the examples can take about 10 minutes. `--timeout` sets a limit, but on the whole transfer too, so leave time for your files.",
  },
  {
    title: "The link must outlive the job",
    body: "A link lasts 24 hours unless you say otherwise, so a nightly job would fail on its second night. Choose a longer life, such as `--expires 30d`. When the job ends, run `peerdrop token list` and `peerdrop token revoke ID`.",
  },
  {
    title: "One id for each delivery",
    body: "For example `nightly-report-2026-12-25`. Use the same id again only to go on with that delivery.",
  },
  {
    title: "After source_changed, check first",
    body: "A file rewritten with the same bytes gives `source_changed` too, and sending it under a new id would make a second copy. Run `check` with the old id. If that delivery arrived, report it. Never send again without asking.",
  },
  {
    title: "Show reason and message",
    body: "`reason` is the fixed word for your code. `message` says the rest.",
  },
]

/** Prints the newest commit, to test and then pin. */
const newestCommit = `git ls-remote ${repo} HEAD`

export const install = `# COMMIT is the one you tested. This prints the newest:
${newestCommit}
cargo install --locked --git ${repo} --rev COMMIT peerdrop-cli`

export const rustDependency = `# COMMIT is the one you tested. This prints the newest:
# ${newestCommit}
[dependencies]
peerdrop = { git = "${repo}", rev = "COMMIT" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }`

export const agentPrompt = `Add PeerDrop file transfer to this project.

PeerDrop is an open protocol that sends files directly between two programs. It is new, so do not work from memory. Read these first:
1. ${siteUrl}/llms.txt (the index; its links start at ${siteUrl})
2. ${siteUrl}/build.md (which route fits which app)
3. The page for your route: /docs/agent-skill.md for the command, /docs/rust.md for Rust, /docs/other-languages.md for web, mobile and C, /docs/implement.md for your own peer

Then look at this project, tell me which route fits and why, and wait for my answer before you write code.

Rules:
- No registry has a package. Do not install one named peerdrop from npm, PyPI or crates.io. The command comes from ${repo}/releases: pin its version. The library comes from ${repo}: pin a commit. \`${newestCommit}\` prints the newest.
- A PeerDrop link is a password. Pass its file by name. Never print, log or commit what is in it.
- Say a file was delivered only when the receiver confirms it was saved.
- Finish with a real transfer to or from the peerdrop command. Compare the bytes, then tell me what you tested and what is still open.`
