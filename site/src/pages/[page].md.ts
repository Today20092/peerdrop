import type { APIRoute, GetStaticPaths } from "astro"

import { pageMarkdown } from "@/lib/page-markdown"

export const getStaticPaths = (() =>
  Object.keys(pageMarkdown).map((page) => ({
    params: { page },
  }))) satisfies GetStaticPaths

export const GET: APIRoute = ({ params }) =>
  new Response(pageMarkdown[params.page as string], {
    headers: { "Content-Type": "text/markdown; charset=utf-8" },
  })
