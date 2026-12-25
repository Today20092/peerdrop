# PeerDrop website

The public site: what PeerDrop is, who it is for, its features, measurements, security and status, and the documentation. Built with Astro 7, shadcn/ui on the UI SDK base, Tailwind CSS 4 and Pagefind, served as static files by Cloudflare Workers.

## Run it

You need Node 22 or later and pnpm (the version is pinned in `package.json`).

```sh
cd site
pnpm install
pnpm dev        # http://localhost:4321, search is off in dev
pnpm build      # dist/, with the search index
pnpm preview    # serves dist/ the way Cloudflare will
pnpm check      # types, format, lint and build
```

## Where things live

| Job | Open |
| --- | --- |
| Change a page of the site | `src/pages/`, its sections in `src/components/home/` |
| Change a route into an app, or the prompt for agents | `src/data/build.ts`: `/build`, its Markdown twin and the home page read it |
| Change a code example on /build | `src/examples/`. The page shows these files, so run them against a real `peerdrop` first |
| Change a measured number | `src/data/facts.ts`, only after its source in `docs/benchmarks/` changes |
| Change a feature or its state | `src/data/capabilities.ts` |
| Change the status page | `src/data/status.ts`, with `docs/roadmap.md` |
| Publish another repository document under /docs | `src/data/docs.ts` |
| Change colours, type or spacing | `src/styles/global.css` |
| Change the navigation or footer | `src/data/site.ts` |

## Rules

- **Documents have one home.** Pages under /docs are the repository's own Markdown files, read at build time. Edit the file in the repository, not a copy. Links to files the site does not publish go to GitHub.
- **Numbers have sources.** Every figure names the benchmark it came from and its conditions. Say when it was one machine or loopback.
- **Every page has a Markdown twin** for agents (`/features.md`, `/docs/spec.md`), and `/llms.txt` routes to them. A new page adds its twin in `src/lib/page-markdown.ts`.
- **Brand files come from `brand/`.** `scripts/sync-brand.mjs` copies them into `public/brand/` before each build; don't edit the copies.
- **React only where something moves.** Search, the theme switch and the phone menu are islands. Everything else renders to static HTML. In `.astro` files, a link that looks like a button is an `<a>` with `buttonVariants`, not `<Button render>`.

## Deploy

`.github/workflows/site.yml` builds every change and deploys from main once the repository has the `CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID` secrets. Optional repository variables: `SITE_URL` (canonical links and sitemap) and `CF_BEACON_TOKEN` (Cloudflare Web Analytics, no cookies). To deploy by hand: `pnpm deploy`.
