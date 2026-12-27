import { readFile } from "node:fs/promises"
import path from "node:path"
import { fileURLToPath } from "node:url"
import type { Loader } from "astro/loaders"
import { z } from "astro/zod"

import { docSources } from "../data/docs"
import { repoBlob, repoTree } from "../data/site"

const rawBase = "https://raw.githubusercontent.com/Today20092/peerdrop/main"

/** Repository path (posix, no leading slash) to its /docs slug. */
const slugBySource = new Map(docSources.map((d) => [d.source, d.slug]))

type Target = "html" | "md"

/**
 * Point a link in a repository file at the right place: a published doc
 * becomes a site link, anything else in the repository goes to GitHub.
 */
export function rewriteHref(
  href: string,
  fromSource: string,
  target: Target
): string {
  if (/^([a-z][a-z0-9+.-]*:|#|\/\/)/i.test(href)) return href
  const [pathPart, hash = ""] = href.split("#", 2)
  const anchor = hash ? `#${hash}` : ""
  if (!pathPart) return href
  const resolved = path.posix.normalize(
    path.posix.join(path.posix.dirname(fromSource), decodeURI(pathPart))
  )
  const clean = resolved.replace(/\/$/, "")
  const slug = slugBySource.get(clean)
  if (slug) return `/docs/${slug}${target === "md" ? ".md" : ""}${anchor}`
  if (/\.(png|jpe?g|gif|svg|webp)$/i.test(clean)) return `${rawBase}/${clean}`
  const isDir = !path.posix.extname(clean)
  return `${isDir ? repoTree : repoBlob}/${clean}${anchor}`
}

/** Rewrite inline and reference links outside fenced code. */
export function rewriteLinks(
  markdown: string,
  fromSource: string,
  target: Target
): string {
  const parts = markdown.split(/(^```[\s\S]*?^```)/m)
  return parts
    .map((part, i) => {
      if (i % 2 === 1) return part
      return part
        .replace(
          /(\]\()(<[^>]+>|[^)\s]+)/g,
          (_m, open: string, href: string) => {
            const bare = href.replace(/^<|>$/g, "")
            return `${open}${rewriteHref(bare, fromSource, target)}`
          }
        )
        .replace(
          /^(\s*\[[^\]]+\]:\s+)(\S+)/gm,
          (_m, open: string, href: string) => {
            return `${open}${rewriteHref(href, fromSource, target)}`
          }
        )
        .replace(
          /(<(?:img|source|a)\b[^>]*?\s(?:src|srcset|href)=")([^"]+)"/g,
          (_m, open: string, href: string) => {
            return `${open}${rewriteHref(href, fromSource, target)}"`
          }
        )
    })
    .join("")
}

/** Split off frontmatter and the first H1, which the page shows itself. */
export function splitDoc(raw: string): { title: string; body: string } {
  let body = raw.replaceAll("\r\n", "\n").replace(/^---\n[\s\S]*?\n---\n/, "")
  let title = ""
  body = body.replace(/^# (.+)\n+/m, (_m, h: string) => {
    title = h.replace(/`/g, "").trim()
    return ""
  })
  return { title, body }
}

export function repoRoot(rootUrl: URL): string {
  return path.resolve(fileURLToPath(rootUrl), "..")
}

export function repoDocsLoader(): Loader {
  return {
    name: "repo-docs",
    schema: z.object({
      slug: z.string(),
      source: z.string(),
      group: z.string(),
      title: z.string(),
      label: z.string(),
      description: z.string(),
      markdown: z.string(),
    }),
    async load({ config, store, renderMarkdown, watcher, logger }) {
      const root = repoRoot(config.root)
      const sync = async () => {
        store.clear()
        for (const doc of docSources) {
          const file = path.join(root, doc.source)
          const raw = await readFile(file, "utf8")
          const { title, body } = splitDoc(raw)
          const data = {
            slug: doc.slug,
            source: doc.source,
            group: doc.group,
            title: title || doc.label || doc.slug,
            label: doc.label ?? title,
            description: doc.description,
            markdown: `# ${title}\n\n${rewriteLinks(body, doc.source, "md")}`,
          }
          store.set({
            id: doc.slug,
            data,
            body,
            rendered: await renderMarkdown(
              rewriteLinks(body, doc.source, "html"),
              {
                fileURL: new URL(`file://${file}`),
              }
            ),
          })
        }
        logger.info(`Loaded ${docSources.length} documents from the repository`)
      }
      await sync()
      const files = new Set(docSources.map((d) => path.join(root, d.source)))
      for (const f of files) watcher?.add(f)
      watcher?.on("change", async (changed) => {
        if (files.has(changed)) await sync()
      })
    },
  }
}
