/**
 * Sends a page at the site's old address to the same page at the new one.
 * Gives an agent that asks for Markdown (`Accept: text/markdown`) the Markdown
 * of the page it names. Everybody else gets the page. See wrangler.jsonc for
 * the paths that come here; the others are plain files.
 */

const OLD_HOST = "peerdrop-site.ayoub-abedrabbo.workers.dev"
const HOST = "peerdrop.usewaft.app"

/** Whether `accept` names Markdown, and likes it no less than HTML. */
export function wantsMarkdown(accept) {
  const liking = (type) => {
    for (const part of (accept ?? "").toLowerCase().split(",")) {
      const [name, ...parameters] = part.split(";").map((s) => s.trim())
      if (name !== type) continue
      const q = parameters.find((p) => p.startsWith("q="))
      return q ? Number(q.slice(2)) || 0 : 1
    }
    return 0
  }
  const markdown = liking("text/markdown")
  return markdown > 0 && markdown >= liking("text/html")
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url)
    if (url.hostname === OLD_HOST) {
      url.hostname = HOST
      return Response.redirect(url, 301)
    }
    let response
    if (wantsMarkdown(request.headers.get("Accept"))) {
      url.pathname = `${url.pathname.replace(/\/+$/, "") || "/index"}.md`
      response = await env.ASSETS.fetch(new Request(url, request))
    }
    // A page that has no Markdown answers as it always did.
    if (!response || response.status === 404)
      response = await env.ASSETS.fetch(request)
    response = new Response(response.body, response)
    // One address has two answers now: a cache has to keep them apart.
    response.headers.append("Vary", "Accept")
    return response
  },
}
