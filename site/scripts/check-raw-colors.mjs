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

// Ignore HTML entities (&#8217;), URL fragments (href="#anchor"), and non-color hashes;
// match CSS hex colors (#rgb, #rgba, #rrggbb, #rrggbbaa), CSS color functions,
// and raw named SVG/CSS colors on fill/stroke attributes.
const RAW_COLOR_RE =
  /(?<![&a-zA-Z0-9/-])#(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{4}|[0-9a-fA-F]{3})(?![0-9a-fA-F-])|(?<![a-zA-Z0-9-])(?:rgba?|hsla?|oklch|oklab|hwb|color)\(|\b(?:fill|stroke)=["'](?:white|black|red|blue|green|gray|grey|yellow|orange|purple|pink|cyan|magenta|silver|navy|teal|maroon|olive|lime|aqua|fuchsia)["']/gi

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

function maskHrefFragments(line) {
  return line.replace(/\bhref=["'][^"']*#[a-zA-Z0-9_-]+["']/gi, (match) =>
    " ".repeat(match.length)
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
    const line = maskHrefFragments(lines[i])
    for (const match of line.matchAll(RAW_COLOR_RE)) {
      violations.push({
        file: rel,
        line: i + 1,
        token: match[0],
        snippet: lines[i].trim(),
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
    "Use semantic design tokens from site/src/styles/global.css instead of raw hex, color functions, or named SVG colors."
  )
  console.error(
    "Examples: fill-photo-sky, fill-photo-sun, fill-photo-hill, fill-badge-success, text-foreground, bg-card, or color-mix(in srgb, var(--term) 45%, transparent)."
  )
  process.exit(1)
}

console.log(
  `ok   check:colors (no raw colors outside src/styles/global.css; ${scanned} files scanned)`
)
