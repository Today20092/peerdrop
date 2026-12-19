import { defineCollection } from "astro:content"

import { repoDocsLoader } from "./lib/repo-docs"

const docs = defineCollection({ loader: repoDocsLoader() })

export const collections = { docs }
