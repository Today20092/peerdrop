import type { APIRoute } from "astro"

import { docSources } from "@/data/docs"
import { install, site } from "@/data/site"

const line = (slug: string) => {
  const d = docSources.find((x) => x.slug === slug)
  if (!d) throw new Error(`No doc ${slug}`)
  return `- [${d.label}](/docs/${d.slug}.md): ${d.description}`
}

export const GET: APIRoute = () =>
  new Response(
    `# PeerDrop

> ${site.description}

Every page of this site is also Markdown: add .md to its address, or ask for it with Accept: text/markdown. Links that carry a token are secrets: pass such a file to the program by name and leave it unread.

${line("first-transfer")}

## Move files

- Install the latest release with \`${install.unix}\` or, in Windows PowerShell, \`${install.windows}\`. Run \`peerdrop --version\` to confirm which release you installed.
- Install both skills: \`${install.skills}\`
${line("agent-skill")}
${line("commands")}
${line("support")}

## Build it into an app

- [Choose your route](/build.md): start here. What to use for a script, Rust, a web page, Android, iOS, C or your own peer, with Node, Python and Rust examples
${line("implement")}
${line("rust")}
${line("other-languages")}
${line("spec")}
${line("verification-kit")}

## About the project

- [Overview](/index.md): what it does and does not do, how it works, quick start
- [How it works](/how-it-works.md): the layers, one file step by step with its code, and which apps it reaches
- [Compare](/compare.md): LocalSend, Magic Wormhole, croc, DashBeam, PairDrop, iroh-blobs and Pear, with sources, and when to choose each
- [Features](/features.md): guarantees, the baseline, seven capabilities and experiments
- [Performance](/performance.md): measured numbers with their sources
- [Security](/security.md): what is protected and what is not reviewed
- [Status](/status.md): what version 2.0 promises, and the work that comes after it
- [What's new](/whats-new.md): what each day of changes brought

## Optional

${line("rules-by-role")}
${line("compatibility")}
${line("versioning")}
${line("extensions")}
${line("agent-trials")}
${line("agent-build-trial")}
${line("roadmap")}
${line("security-policy")}
${line("report-a-bug")}
`,
    { headers: { "Content-Type": "text/plain; charset=utf-8" } }
  )
