// @ts-check

import react from "@astrojs/react"
import sitemap from "@astrojs/sitemap"
import tailwindcss from "@tailwindcss/vite"
import { defineConfig } from "astro/config"

// Set SITE_URL once the site has an address, so canonical links and the
// sitemap use it.
const site = process.env.SITE_URL || undefined

// https://astro.build/config
export default defineConfig({
  site,
  trailingSlash: "never",
  build: { format: "file" },
  integrations: [react(), ...(site ? [sitemap()] : [])],
  markdown: {
    shikiConfig: { theme: "github-dark-default", wrap: false },
  },
  vite: {
    plugins: [tailwindcss()],
  },
})
