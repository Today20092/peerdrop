// Fail if any file in site/src/ (outside src/styles/global.css) uses raw color
// literals instead of semantic design tokens.
import { readdir, readFile } from "node:fs/promises"
import path from "node:path"
import { fileURLToPath } from "node:url"

const here = path.dirname(fileURLToPath(import.meta.url))
const siteRoot = path.resolve(here, "..")
const srcRoot = path.join(siteRoot, "src")

const IGNORED_FILES = new Set(["src/styles/global.css"])
const THEME_COLOR_FILE = "src/layouts/base.astro"
const THEME_COLOR_META_RE = /<meta\b[^>]*\bname=["']theme-color["'][^>]*>/gis

const RAW_COLOR_RE =
  /#[0-9a-fA-F]{3,8}\b|(?<![a-zA-Z0-9-])(?:rgba?|hsla?|oklch)\(/g

async function walk(dir) {
  const entries = await readdir(dir, { withFileTypes: true })
  const files = []
  for (const entry of entries) {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) {
      files.push(...(await walk(full)))
    } else if (entry.isFile()) {
      files.push(full)
    }
  }
  return files
}

function maskThemeColorMeta(text) {
  return text.replace(THEME_COLOR_META_RE, (match) =>
    match.replace(/[^\n]/g, " ")
  )
}

const files = (await walk(srcRoot)).sort()
const violations = []
let scanned = 0

for (const file of files) {
  const rel = path.relative(siteRoot, file).split(path.sep).join("/")
  if (IGNORED_FILES.has(rel)) continue

  const buf = await readFile(file)
  if (buf.subarray(0, 8192).includes(0)) continue
  scanned += 1

  let text = buf.toString("utf8")
  if (rel === THEME_COLOR_FILE) {
    text = maskThemeColorMeta(text)
  }

  const lines = text.split(/\r?\n/)
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i]
    for (const match of line.matchAll(RAW_COLOR_RE)) {
      violations.push({
        file: rel,
        line: i + 1,
        token: match[0],
        snippet: line.trim(),
      })
    }
  }
}

if (violations.length > 0) {
  console.error(
    `FAIL check:colors (${violations.length} raw color violation(s) found):`
  )
  for (const v of violations) {
    console.error(
      `  ${v.file}:${v.line}: raw color "${v.token}" (${v.snippet})`
    )
  }
  console.error("")
  console.error(
    "Use semantic design tokens from site/src/styles/global.css instead of raw hex, rgb(), hsl(), or oklch() values."
  )
  console.error(
    "Examples: fill-sky, fill-primary-foreground, fill-accent-foreground, fill-success, text-foreground, bg-card, or color-mix(in srgb, var(--term) 45%, transparent)."
  )
  process.exit(1)
}

console.log(
  `ok   check:colors (no raw colors outside src/styles/global.css; ${scanned} files scanned)`
)
