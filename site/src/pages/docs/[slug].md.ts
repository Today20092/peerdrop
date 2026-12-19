import type { APIRoute, GetStaticPaths } from "astro"
import { getCollection } from "astro:content"

export const getStaticPaths = (async () => {
  const docs = await getCollection("docs")
  return docs.map((doc) => ({
    params: { slug: doc.id },
    props: { markdown: doc.data.markdown },
  }))
}) satisfies GetStaticPaths

export const GET: APIRoute = ({ props }) =>
  new Response(props.markdown as string, {
    headers: { "Content-Type": "text/markdown; charset=utf-8" },
  })
