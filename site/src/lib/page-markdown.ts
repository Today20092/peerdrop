/**
 * Markdown twins of the site's own pages, for agents. Built from the same
 * data modules as the pages, so the two say the same thing.
 */
import {
  agentPrompt,
  effortLabel,
  install as pinnedInstall,
  routes,
  rustDependency,
  unpublished,
} from "../data/build"
import {
  baseline,
  core,
  does,
  doesNot,
  extensions,
  guarantees,
  stateLabel,
} from "../data/capabilities"
import { docGroups, docSources } from "../data/docs"
import { latency, recovery, scale, throughput, type Row } from "../data/facts"
import { repo, site } from "../data/site"
import { asOf, blockers, groups } from "../data/status"
import sendJs from "../examples/send.mjs?raw"
import sendPy from "../examples/send.py?raw"
import sendRs from "../examples/send.rs?raw"

const list = (items: string[]) => items.map((i) => `- ${i}`).join("\n")
const table = (rows: Row[]) =>
  [
    "| Case | Result | Conditions |",
    "| --- | --- | --- |",
    ...rows.map(
      (r) =>
        `| ${r.label} | ${r.value} | ${r.note} [Source](${r.source.href}) |`
    ),
  ].join("\n")

const install =
  "cargo install --locked --git https://github.com/Today20092/peerdrop peerdrop-cli"

const quickStart = `## Quick start

Install the command (Rust 1.92 or later and a C compiler):

\`\`\`sh
${install}
\`\`\`

On the computer that receives:

\`\`\`sh
peerdrop serve
peerdrop token create --into ./inbox --expires 24h --link-file inbox.secret
\`\`\`

\`inbox.secret\` works like a password. Move it to the sender privately, then:

\`\`\`sh
peerdrop send ./report.pdf ./photos --to inbox.secret
\`\`\`

The reply says \`"state": "arrived"\` once the receiver has checked and saved every file. To put this in an app, [choose your route](/build.md).`

const docsIndex = docGroups
  .map(
    (g) =>
      `### ${g}\n\n` +
      docSources
        .filter((d) => d.group === g)
        .map((d) => `- [${d.label}](/docs/${d.slug}.md): ${d.description}`)
        .join("\n")
  )
  .join("\n\n")

const fence = (lang: string, code: string) =>
  `\`\`\`${lang}\n${code.trim()}\n\`\`\``

/** A site page's Markdown twin. Links that leave the site stay as they are. */
const twin = (href: string) =>
  href.startsWith("/") ? href.replace(/(#|$)/, ".md$1") : href

const examples: Record<string, string> = {
  command: `Install it, with the commit you tested in place of COMMIT:

${fence("sh", pinnedInstall)}

Send, and act on the reply. \`recovery\` says how to go on: run \`check\` or \`retry\` with the same id. At \`confirm_copy\` stop and ask the user, because sending again may make a second copy. Without the field, read \`ok\`, \`state\` and \`reason\`. Never run the text of \`next\` in a shell.

Node, \`send.mjs\`:

${fence("js", sendJs)}

Python, \`send.py\`:

${fence("python", sendPy)}

To receive, keep \`peerdrop serve\` running and read its output line by line. Each line is one JSON event: \`ready\`, then \`received\` with \`"state":"arrived"\` and the \`saved\` paths. Allow a sender with \`peerdrop token create --into ./inbox --expires 24h --link-file inbox.secret\`. The link file is a password.`,
  rust: `${fence("toml", rustDependency)}

${fence("rust", sendRs)}`,
  peer: `Check your peer from the root of the PeerDrop repository:

${fence("sh", "uv run --project interop/python python interop/python/kit.py --role minimal-receiver -- YOUR_ADAPTER")}`,
}

export const pageMarkdown: Record<string, string> = {
  index: `# PeerDrop

> ${site.description}

PeerDrop is an open protocol (version 2 is a draft), a Rust library and the \`peerdrop\` command. A Python peer was written from the specification alone. Code under MIT or Apache 2.0; the specification also under CC0. Source: ${repo}

## What it does

${list(does)}

## What it does not do

${list(doesNot)}

## How it works

1. **Grant.** The receiver makes a link that allows one thing, such as sending into one folder for a day. The link is a secret and never crosses the wire.
2. **Connect.** The sender dials over iroh. Both keys are proven, the connection is encrypted, and the route policy is settled before dialling.
3. **Transfer and check.** The receiver approves the offer, checks each file with BLAKE3 before naming it, and answers with what was saved. A cut transfer resumes and sends only what is missing.

## Ways in

[Choose your route](/build.md) by what you are building:

${routes.map((r) => `- ${r.building}: [${r.take}](/build.md#${r.id})`).join("\n")}

${quickStart}

## More

- [Why PeerDrop](/why.md), [Features](/features.md), [Performance](/performance.md), [Security](/security.md), [For agents](/agents.md), [Status](/status.md)
`,

  build: `# Build with PeerDrop

Pick what you are building. If the app can start a program, take the command: it is the least work. ${unpublished}

| You are building | Take | Your work |
| --- | --- | --- |
${routes.map((r) => `| ${r.building} | [${r.take}](#${r.id}) | ${effortLabel[r.effort]} |`).join("\n")}

${routes
  .map((r) =>
    [
      `<a id="${r.id}"></a>\n\n## ${r.take}`,
      `For: ${r.building}. ${r.why}`,
      `**Your work.** ${r.work}`,
      `**Limits**\n\n${list(r.limits)}`,
      examples[r.id],
      `Go on: ${r.links.map((l) => `[${l.label}](${twin(l.href)})`).join(", ")}`,
    ]
      .filter(Boolean)
      .join("\n\n")
  )
  .join("\n\n")}

## Prompt for a coding agent

${fence("text", agentPrompt)}
`,

  why: `# Why PeerDrop

Apps can already show files well. What they lack is a common, safe way to move files between each other. PeerDrop is that layer: one open protocol any app can speak, so a file can go from an editor to a phone, or from a script to an agent, whatever each side runs.

## The problem

- Every file sharing app builds its own transfer, and none of them talk to each other.
- To send to someone, they install your app, or you both upload to a server.
- Agents need a command with stable output, honest results and secrets they never read.

## Principles

- **A protocol, not a product.** Your app keeps its interface, users and name.
- **Small enough to build quickly.** The baseline is one verified file with accept, decline and cancel. Everything else is negotiated.
- **Written so a second team can build it.** The Python peer was written from the specification without the Rust code; a fresh agent built a third peer from the documents.
- **Honest by default.** Only a checked and written file counts as saved. A missing feature never weakens a request.
- **Nobody in the middle.** No account, no server of its own. A relay cannot read what it carries, and you can run your own.
- **Open for anyone.** MIT or Apache 2.0, specification also CC0.

## Origin

PeerDrop came out of Waft, a file sharing app. Waft speaks version 1 today and moves to version 2 when it is released. You never need Waft to use PeerDrop.
`,

  features: `# Features

## Guarantees

${guarantees.map((g) => `- **${g.title}.** ${g.body}`).join("\n")}

## The baseline

${baseline.summary}

## The seven core capabilities

Peers list what they support in their first message and use what both have. The Rust and Python peers support all seven.

${core.map((c) => `- **${c.name}** (\`${c.code}\`): ${c.summary} [Rule](/docs/spec.md#${c.spec})`).join("\n")}

## Extensions and experiments

Off until a person turns them on; none holds up version 2.0.

${extensions.map((e) => `- **${e.name}**${e.code ? ` (\`${e.code}\`)` : ""}, ${stateLabel[e.state].toLowerCase()}: ${e.summary}`).join("\n")}
`,

  performance: `# Performance

Every number comes from a benchmark in the repository. Most were taken on one Windows 11 PC (Ryzen 9 3950X, 40 GB), many over loopback. Measurements on real LAN, WAN and relay paths are open work (#34) and block v2.0.

## Throughput

${table(throughput)}

## Time to first byte

${table(latency)}

## Many files and large folders

${table(scale)}

## Recovery

${table(recovery)}
`,

  security: `# Security

PeerDrop is built to fail closed. **There has been no outside security review.** One is planned before version 2.0.

## What every transfer gets

${guarantees.map((g) => `- **${g.title}.** ${g.body}`).join("\n")}

## Not reviewed from outside

- Spoken codes and pairing (SPAKE2, RFC 9382): off by default until an outside review.
- Access tokens, and writing received files: tested and audited inside the project only.
- Local-only during network changes: not verified on Linux and macOS.

## Exposed by design

- A link with a token grants what it says to whoever holds it.
- With compression on, packed sizes can leak; with content reuse on, a sender can infer an earlier file is present.
- A relay sees timing and volume, not content.
- Archives are not signed.

## Report a vulnerability

Use "Report a vulnerability" in the GitHub Security tab: ${repo}/security/advisories/new. Never send a real link, token, code or key. See the [security policy](/docs/security-policy.md).
`,

  agents: `# PeerDrop for agents

An agent can move files with the \`peerdrop\` command, or build PeerDrop into a new app from the documents. Every page of this site is also Markdown: add \`.md\` to its address. Start at [/llms.txt](/llms.txt).

## What the command gives an agent

- One JSON object per command. Read \`ok\` and \`reason\`. Names, fields, reasons and exit codes are stable; new fields may appear.
- A \`recovery\` field: \`check\`, \`retry\` or \`confirm_copy\` (stop and ask the owner before a second copy may arrive).
- Secrets in files: pass the link file's name to \`peerdrop\` and never read it.
- \`peerdrop describe\` prints every command, option, reason and exit code as JSON.
- \`peerdrop doctor\` and \`--trace-out\` hold only numbers and words from a fixed list.

Install the skill that matches the command's version:

\`\`\`sh
peerdrop skill --into ~/.claude/skills
\`\`\`

## Start here

- [Skill for the command](/docs/agent-skill.md)
- [Skill to implement PeerDrop](/docs/implement.md)
- [Message schema](${repo}/blob/main/docs/protocol/schema/peerdrop-v2.schema.json)
- [Agent trials](/docs/agent-trials.md): 9 of 9 runs reached the right end; no agent read a secret.
- [Agent build trial](/docs/agent-build-trial.md): a fresh agent built a passing Python peer from the documents.
`,

  status: `# Status of PeerDrop v2

As of ${asOf}. Version 2 is a draft: a commit may change any rule while the wire name stays \`/peerdrop/2\`.

## Before version 2.0

${list(blockers)}

${groups
  .map(
    (g) =>
      `## ${g.name} (#${g.issue})\n\n` +
      [
        ...g.open.map(
          (o) =>
            `- [ ] ${o.title} (#${o.issue})${o.blocks ? ", blocks 2.0" : ", post-v2"}: ${o.note}`
        ),
        ...g.done.map((d) => `- [x] ${d}`),
      ].join("\n")
  )
  .join("\n\n")}

The full work map: [/docs/roadmap.md](/docs/roadmap.md)
`,

  docs: `# PeerDrop documentation

${quickStart}

## All documentation

${docsIndex}
`,
}
