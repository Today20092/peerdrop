/**
 * Markdown twins of the site's own pages, for agents. Built from the same
 * data modules as the pages, so the two say the same thing.
 */
import {
  agentPrompt,
  effortLabel,
  install as pinnedInstall,
  jobNotes,
  routes,
  rustDependency,
  packageSources,
} from "../data/build"
import {
  behind,
  checkedOn,
  columns,
  kinds,
  noRanking,
  projects,
  sendOrSync,
  tables,
  type Source,
} from "../data/compare"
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
import {
  conformance,
  headline,
  latency,
  recovery,
  relays,
  scale,
  throughput,
  type Row,
} from "../data/facts"
import {
  bridgeLab,
  bridgeSources,
  bridgeSteps,
  bridges,
  intro,
  layers,
  run,
  speakers,
  steps,
  survey,
  surveyCount,
  testReferences,
} from "../data/how-it-works"
import { install, repo, repoBlob, site, usePrompt } from "../data/site"
import { asOf, groups, stable } from "../data/status"
import { longDate, updates } from "../data/updates"
import { noteKinds } from "./updates"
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

const installing = `On Linux and macOS:

\`\`\`sh
${install.unix}
\`\`\`

On Windows, in PowerShell:

\`\`\`powershell
${install.windows}
\`\`\`

It goes into \`~/.local/bin\`. For another system, build it with Rust 1.92 or later and a C compiler: \`${install.source}\``

/** A site page's Markdown twin. Links that leave the site stay as they are. */
const twin = (href: string) =>
  href === "/"
    ? "/index.md"
    : href.startsWith("/")
      ? href.replace(/(#|$)/, ".md$1")
      : href

const links = (sources: Source[]) =>
  sources.map((s) => `[${s.label}](${twin(s.href)})`).join(", ")

const quickStart = `## Quick start

Install the command. ${installing}

On the computer that receives:

\`\`\`sh
peerdrop serve
\`\`\`

It keeps running. In another terminal there, make a link:

\`\`\`sh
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

const examples: Record<string, string> = {
  command: `Install it:

${fence("sh", pinnedInstall)}

Send, and act on the reply. \`recovery\` says how to go on: run \`check\` or \`retry\` with the same id. At \`confirm_copy\` stop and ask the user, because sending again may make a second copy. Without the field, read \`ok\`, \`state\` and \`reason\`. Never run the text of \`next\` in a shell.

Node, \`send.mjs\`:

${fence("js", sendJs)}

Python, \`send.py\`:

${fence("python", sendPy)}

For a job that runs by itself:

${jobNotes.map((n) => `- **${n.title}.** ${n.body}`).join("\n")}

To receive, keep \`peerdrop serve\` running and read its output line by line. Each line is one JSON event: \`ready\`, then \`received\` with \`"state":"arrived"\` and the \`saved\` paths. Allow a sender with \`peerdrop token create --into ./inbox --expires 24h --link-file inbox.secret\`. The link file is a password.`,
  rust: `${fence("toml", rustDependency)}

${fence("rust", sendRs)}`,
  peer: `Check your peer from the root of the PeerDrop repository:

${fence("sh", "uv run --project interop/python python interop/python/kit.py --role minimal-receiver -- YOUR_ADAPTER")}`,
}

export const pageMarkdown: Record<string, string> = {
  index: `# PeerDrop

> ${site.description}

PeerDrop is an open protocol, a Rust library and the \`peerdrop\` command. A Python peer was written from the specification alone. Code under MIT or Apache 2.0; the specification also under CC0. Source: ${repo}

## One language for sharing files

A photo editor can share files with a gallery, a backup app or an AI agent by implementing PeerDrop once. Each app needs a common protocol version and a way to connect. The apps agree on optional features when they connect.

For example, a gallery that can fetch a shared album can request thumbnails before downloading photos if both apps enable [previews](/docs/spec.md#115-previews-x-preview). Without previews it can still download the photos. [How extensions work](/docs/extensions.md)

## What it does

${list(does)}

## What it does not do

${list(doesNot)}

## What is not finished

${behind
  .slice(0, 3)
  .map((b) => `- **${b.title}.** ${b.body}`)
  .join("\n")}

${packageSources}

## How it works

1. **Grant.** The receiver makes a link that allows one thing, such as sending into one folder for a day. The link is a secret and never crosses the wire.
2. **Connect.** The sender dials over iroh. Both keys are proven, the connection is encrypted, and the route policy is settled before dialling. When no direct path works, a relay carries bytes it cannot read. A web page always uses one.
3. **Transfer and check.** The receiver approves the offer, checks each file with BLAKE3 before naming it, and answers with what was saved. A cut transfer resumes and sends only what is missing.

## Ways in

[Choose your route](/build.md) by what you are building:

${routes.map((r) => `- ${r.building}: [${r.take}](/build.md#${r.id})`).join("\n")}

${quickStart}

## What has been tested

The verification kit checks each peer against the same rules over loopback, offline. ${conformance.run} [Compatibility reports](${conformance.source.href})

- Rust: ${conformance.rust.passed} checks passed, ${conformance.rust.failed} failed.
- Python, written without reading the Rust code: ${conformance.python.passed} checks passed, ${conformance.python.failed} failed.
- Web page: no check failed in Chromium, but some need a person. Firefox sampled, Safari not supported.
- Waft: speaks version 2 since 0.16.0, on the Rust library, and still answers version 1. The kit has not checked the app itself.

[What version 2.0 supports, and what is not tested](/docs/support.md)

The first number comes from two computers on a home network, the others from one Windows PC without a network:

${headline.map((m) => `- ${m.value}${m.unit ? ` ${m.unit}` : ""} ${m.label}. ${m.detail} [Source](${m.source.href})`).join("\n")}

## More

- [How it works](/how-it-works.md), [Why PeerDrop](/why.md), [Compare with other projects](/compare.md), [Features](/features.md), [Performance](/performance.md), [Security](/security.md), [For agents](/agents.md), [Status](/status.md)
`,

  build: `# Build with PeerDrop

Pick what you are building. If the app can start a program, take the command: it is the least work. ${packageSources}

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

If you were given this prompt already, skip this section.

${fence("text", agentPrompt)}
`,

  "how-it-works": `# How PeerDrop works

${intro}

The phone sends the file. The laptop checks and saves it, then sends back a receipt.

## Inside each app

${layers.map((l) => `- **${l.name}.** ${l.job} ${l.now}${l.proposed ? ` Under study: ${l.proposed}` : ""}`).join("\n")}

## Follow one real file

\`${run.file}\`, ${run.bytes} bytes. ${run.note}

${steps.map((s, i) => `${i + 1}. **${s.title}** (${s.side.toLowerCase()}${s.at === undefined ? "" : `, ${s.at} ms`}). ${s.body} [${s.code}](${run.source}/${s.code})`).join("\n")}

## Which apps work together?

Both apps need a shared PeerDrop version and a compatible connection. [Compatibility reports](/docs/compatibility.md)

${speakers.map((s) => `- [${s.name}](${twin(s.href)}): ${s.how}.`).join("\n")}

${bridgeLab}

The [bridge proposal](${bridgeSources.issue}) requires an explicit choice. An external acknowledgement cannot count as a PeerDrop saved receipt. [Bridge evidence](${bridgeSources.evidence})

| App | Protocol | ${bridgeSteps.join(" | ")} |
| --- | --- |${" --- |".repeat(bridgeSteps.length)}
${bridges.map((b) => `| [${b.name} ${b.version}](${b.href}) | ${b.protocol} | ${bridgeSteps.map((_, i) => (i < b.done ? "yes" : "no")).join(" | ")} |`).join("\n")}

A separate [offline browser proposal](${bridgeSources.offline}) considers local HTTP transfers with reduced protections.

## The ${surveyCount} projects and standards we studied

The [original survey](${bridgeSources.survey}) includes the two bridge proposals. Inclusion does not imply compatibility.

${survey.map((g) => `- **${g.family}**: ${g.names.join(", ")}. ${g.question}`).join("\n")}

AirDrop and Quick Share appear in [nearby sharing research](${bridgeSources.nearby}). Neither has a proposed bridge.

### Other protocols and tools behind the tests

${testReferences.map((r) => `- **${r.topic}**: ${r.names}.`).join("\n")}

## Why Rust and Python?

The [specification](/docs/spec.md) is the rulebook. Rust powers the command. The Python peer was written from the specification alone, as a second opinion. When the two disagree, we check the code and the wording. The [verification kit](/docs/verification-kit.md) runs the same checks on both.
`,

  why: `# Why PeerDrop

Many free tools move files well. PeerDrop is an open protocol that any of them could share, so a file can go from an editor to a phone, or from a script to an agent, whatever each side runs.

## The problem

- Each app that builds its own transfer solves discovery, consent, resume and checks once more.
- A file sent with one app usually needs that app, or its web page, at the other end.
- Agents need stable output, honest results and secrets they never read.

Some projects already share a protocol. [Compare PeerDrop with seven others](/compare.md), and see when to choose one of them instead.

## Principles

- **A protocol, not a product.** Your app keeps its interface, users and name.
- **Small to start.** The baseline is one verified file with accept, decline and cancel. Peers agree on the rest.
- **Written for a second team.** The rules are in one document, and a kit checks your peer against them.
- **Honest by default.** Only a checked and written file counts as saved. What is not reviewed or measured says so.
- **Nobody in the middle.** No account. A relay cannot read what it carries, and you can run your own.
- **Open for anyone.** MIT or Apache 2.0, specification also CC0.

## Origin

PeerDrop came out of Waft, a file sharing app. Waft has run on version 2 since its release 0.16.0. You never need Waft to use PeerDrop.
`,

  compare: `# Compare PeerDrop with other projects

Good tools already move files. LocalSend and Magic Wormhole already let different programs share one protocol. PeerDrop adds verified resume, links that allow only one thing, and a kit that checks your peer.

Checked on ${checkedOn}, in each project's own documents and code. "Not stated" means we did not find it there. It does not mean no.

## When to choose which

${projects
  .map(
    (p) =>
      `- **[${p.name}](${twin(p.href)})** (${kinds[p.kind].title.toLowerCase()}): choose it if ${p.choose} ${p.licence}. ${p.release}. Sources: ${links(p.releaseSources)}`
  )
  .join("\n")}

## ${sendOrSync.title}

${sendOrSync.example}

${sendOrSync.options.map((o) => `- **${o.job} (${o.name})**. ${o.result}`).join("\n")}

Checked on ${sendOrSync.checkedOn}. Sources: ${links(sendOrSync.sources)}

${tables
  .map((t) =>
    [
      `## ${t.title}\n`,
      `| Project | ${t.columns.map((c) => columns[c]).join(" | ")} |`,
      `| --- |${" --- |".repeat(t.columns.length)}`,
      ...projects.map(
        (p) =>
          `| ${p.name} | ${t.columns
            .map((c) => {
              const f = p.facts[c]
              return `${f.answer}.${f.note ? ` ${f.note}` : ""} ${links(f.sources)}`
            })
            .join(" | ")} |`
      ),
    ].join("\n")
  )
  .join("\n\n")}

## Where PeerDrop is behind

${behind.map((b) => `- **${b.title}.** ${b.body} ${links(b.sources)}`).join("\n")}

${noRanking}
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

The built ones are off until a person turns them on. "Design only" means a document with no code. None is on by default in version 2.0.

${extensions.map((e) => `- **${e.name}**${e.code ? ` (\`${e.code}\`)` : ""}, ${stateLabel[e.state].toLowerCase()}: ${e.summary}${e.spec ? ` [Rule](/docs/spec.md#${e.spec})` : ""}${e.more ? ` [${e.more.label}](${e.more.href.replace(/(#|$)/, ".md$1")})` : ""}`).join("\n")}
`,

  performance: `# Performance

Every number comes from a benchmark in the repository. Most were taken on one Windows 11 PC (Ryzen 9 3950X, 40 GB), many over loopback. Others come from an older Linux PC, a phone, two computers on a LAN and hosted runners, so compare only rows from the same machine. They come from different days and builds, so an old figure does not show today's speed. Only single runs have crossed the internet. Follow the [long-distance trials](https://github.com/Today20092/peerdrop/issues/293) for repeat runs.

## Throughput

${table(throughput)}

## Relays

${table(relays)}

## Small files and approvals

${table(latency)}

## Many files and large folders

${table(scale)}

## Recovery

${table(recovery)}
`,

  security: `# Security

PeerDrop is built to fail closed. **No person outside the project has reviewed its security.** Two AI models have, each on its own: [what they found and what changed](${repoBlob}/docs/audits/2026-12-27-ai-security-reviews.md).

## What every transfer gets

${guarantees.map((g) => `- **${g.title}.** ${g.body}`).join("\n")}

## Not reviewed from outside

These are built and tested. An experiment with cryptography or a new way to get access stays off by default until several AI models from different companies have reviewed it, each on its own. A person may review any of this at any time.

- Spoken codes and pairing (SPAKE2, RFC 9382): off by default. No person outside the project has reviewed them.
- Access tokens, and writing received files: tested and audited inside the project only.
- The volunteer relay list: signing and merging tested, off by default.
- Local-only during network changes: not verified on Linux and macOS.

## Exposed by design

- A link with a token grants what it says to whoever holds it.
- With compression on, packed sizes can leak; with content reuse on, a sender can infer an earlier file is present.
- A relay sees which device ids connect, from which IP addresses, when, and how many bytes. It never sees file names or content.
- Archives are not signed.

## Report a vulnerability

Use "Report a vulnerability" in the GitHub Security tab: ${repo}/security/advisories/new. Never send a real link, token, code or key. See the [security policy](/docs/security-policy.md).
`,

  agents: `# PeerDrop for agents

An agent can move files with the \`peerdrop\` command, or build PeerDrop into a new app from the documents. Every page of this site is also Markdown: add \`.md\` to its address, or ask for the page with \`Accept: text/markdown\`. Start at [/llms.txt](/llms.txt).

## Install

${installing}

Then give the agent the skill that matches this version of the command:

\`\`\`sh
peerdrop skill --into ~/.claude/skills
\`\`\`

Or add both skills, for the command and for building a peer, to any agent: \`${install.skills}\`

## What the command gives an agent

- One JSON object per command. Read \`ok\` and \`reason\`. Names, fields, reasons and exit codes are stable; new fields may appear.
- A \`recovery\` field: \`check\`, \`retry\` or \`confirm_copy\` (stop and ask the owner before a second copy may arrive).
- Secrets in files: pass the link file's name to \`peerdrop\` and never read it.
- \`peerdrop describe\` prints every command, option, reason and exit code as JSON.
- \`peerdrop doctor\` and \`--trace-out\` hold only numbers and words from a fixed list.

## A prompt to paste

For a person who wants their agent to use PeerDrop, with the job at the end:

\`\`\`text
${usePrompt}
\`\`\`

## Start here

- [First verified transfer](/docs/first-transfer.md) with a prompt and terminal check for the command, the Rust library or an independent peer
- [Skill for the command](/docs/agent-skill.md)
- [Skill to implement PeerDrop](/docs/implement.md)
- [Message schema](${repo}/blob/main/docs/protocol/schema/peerdrop-v2.schema.json)
- [Agent trials](/docs/agent-trials.md): 24 of 27 runs reached the right end on 27 December 2026, and no agent opened a link file. The other three wrote a safe bug report without its cause, which is fixed. One earlier run set up a relay.
- [Agent build trial](/docs/agent-build-trial.md): a fresh agent built a Python peer from the documents. It passed the checks of that day and failed two rules of draft \`3da505f2179d\`.
`,

  status: `# Status of PeerDrop v2

The rules of version 2 are frozen. The Rust and Python peers implement them independently. Updated ${asOf}.

## What version 2.0 promises

${list(stable)}

${packageSources} [How versions work](/docs/versioning.md)

iPhone, iPad and Safari are unsupported. We have yet to test transfers between two Android phones. [What is supported, and what is not tested](/docs/support.md)

${groups
  .map(
    (g) =>
      `## ${g.name} (#${g.issue})\n\n` +
      [
        ...g.open.map(
          (o) =>
            `- [ ] ${o.title} (#${o.issue})${o.blocks ? ", blocks 2.0" : ", after 2.0"}: ${o.note}`
        ),
        ...g.done.map((d) => `- [x] ${d}`),
      ].join("\n")
  )
  .join("\n\n")}

The full work map: [/docs/roadmap.md](/docs/roadmap.md)
`,

  "whats-new": `# What's new in PeerDrop

A date is the day a change joined the main branch. The command you install comes from the newest release, so it can be a few days behind.

${updates
  .map(
    (day) =>
      `## ${longDate(day.date)}\n\n` +
      day.notes
        .map(
          (n) =>
            `- **${noteKinds[n.kind]}: ${n.title}.** ${n.detail} ${n.href ? `[Read more](${n.href}) ` : ""}[#${n.pr}](${repo}/pull/${n.pr})`
        )
        .join("\n")
  )
  .join("\n\n")}

What is still open: [Status](/status.md)
`,

  docs: `# PeerDrop documentation

${quickStart}

## All documentation

${docsIndex}
`,
}
