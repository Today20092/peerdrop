import assert from "node:assert/strict"
import test from "node:test"

import worker, { wantsMarkdown } from "./index.js"

const browser =
  "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,*/*;q=0.8"

test("only somebody who asks for Markdown gets it", () => {
  for (const yes of [
    "text/markdown",
    "text/markdown, text/html, */*",
    "Text/Markdown;q=0.9, text/html;q=0.8",
    "text/html;q=0.5,text/markdown",
  ])
    assert.equal(wantsMarkdown(yes), true, yes)
  for (const no of [
    null,
    "",
    "*/*",
    browser,
    "text/html, text/markdown;q=0.5",
    "text/markdown;q=0",
  ])
    assert.equal(wantsMarkdown(no), false, String(no))
})

test("an address has its page and its Markdown", async () => {
  const files = {
    "/index.md": "home",
    "/docs.md": "docs",
    "/docs/spec.md": "spec",
  }
  const ASSETS = {
    fetch: async (request) => {
      const { pathname } = new URL(request.url)
      if (!pathname.endsWith(".md")) return new Response("page")
      const file = files[pathname]
      return new Response(file ?? "none", { status: file ? 200 : 404 })
    },
  }
  const get = async (path, accept) => {
    const headers = { Accept: accept }
    const request = new Request(`https://x.test${path}`, { headers })
    const reply = await worker.fetch(request, { ASSETS })
    assert.equal(reply.headers.get("Vary"), "Accept")
    return reply.text()
  }
  assert.equal(await get("/", "text/markdown"), "home")
  assert.equal(await get("/docs/", "text/markdown"), "docs")
  assert.equal(await get("/docs/spec?a=1", "text/markdown"), "spec")
  assert.equal(await get("/docs/spec", browser), "page")
  assert.equal(await get("/no-twin", "text/markdown"), "page")
})

test("a page at the old address leads to the same page at the new one", async () => {
  const old = "https://peerdrop-site.ayoub-abedrabbo.workers.dev"
  const reply = await worker.fetch(new Request(`${old}/docs/spec?a=1`), {})
  assert.equal(reply.status, 301)
  assert.equal(
    reply.headers.get("Location"),
    "https://peerdrop.usewaft.app/docs/spec?a=1"
  )
})
