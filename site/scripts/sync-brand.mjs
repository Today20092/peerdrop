// Copy the brand files the site serves from brand/ into public/brand/, so
// brand/ stays their only source. Runs before dev and build.
import { cp, mkdir, rm } from "node:fs/promises"
import path from "node:path"
import { fileURLToPath } from "node:url"

const here = path.dirname(fileURLToPath(import.meta.url))
const brand = path.resolve(here, "../../brand")
const out = path.resolve(here, "../public/brand")

const files = [
  "svg/wordmark-color.svg",
  "svg/wordmark-reverse.svg",
  "svg/symbol-color.svg",
  "svg/symbol-reverse.svg",
  "svg/favicon.svg",
  "png/favicon.ico",
  "png/social.png",
  "png/avatar.png",
  "png/symbol.png",
]

await rm(out, { recursive: true, force: true })
await mkdir(out, { recursive: true })
for (const f of files)
  await cp(path.join(brand, f), path.join(out, path.basename(f)))
