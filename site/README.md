# PeerDrop website

The public site: what PeerDrop is, who it is for, its features, measurements, security and status, and the documentation. Built with Astro 7, shadcn/ui on the UI SDK base, Tailwind CSS 4 and Pagefind, served by Cloudflare Workers.

## Run it

You need Node 26 or later and pnpm (the version is pinned in `package.json`).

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
| Change a page of the site | `src/pages/`. The home page's sections are in `src/components/home/` |
| Change what a card, link, icon or heading looks like | [Design rules](#design-rules), then the component named there |
| Change a route into an app, or the prompt for agents | `src/data/build.ts`: `/build`, its Markdown twin and the home page read it |
| Change a code example on /build | `src/examples/`. The page shows these files, so run them against a real `peerdrop` first |
| Tick off a bridge to another app, or change the pictures of how it works | `src/data/how-it-works.ts` |
| Change a measured number | `src/data/facts.ts`, only after its source in `docs/benchmarks/` changes |
| Change a feature or its state | `src/data/capabilities.ts` |
| Tell users about a change | A new file in `src/data/updates/`, see [What's new](#whats-new) |
| Change the status page | `src/data/status.ts`, with `docs/roadmap.md` |
| Publish another repository document under /docs | `src/data/docs.ts` |
| Change colours, type or spacing | `src/styles/global.css` |
| Change the navigation or footer | `src/data/site.ts` |

## Rules

- **Documents have one home.** Pages under /docs are the repository's own Markdown files, read at build time. Edit the file in the repository, not a copy. Links to files the site does not publish go to GitHub.
- **Numbers have sources.** Every figure names the benchmark it came from and its conditions. Say when it was one machine or loopback.
- **Every page has a Markdown twin** for agents (`/features.md`, `/docs/spec.md`), and `/llms.txt` routes to them. A request with `Accept: text/markdown` gets it at the address of the page (`worker/index.js`). A new page adds its twin in `src/lib/page-markdown.ts`.
- **Brand files come from `brand/`.** `scripts/sync-brand.mjs` copies them into `public/brand/` before each build; don't edit the copies.
- **React only where something moves.** Search, the theme switch and the phone menu are islands. Everything else renders to static HTML. In `.astro` files, a link that looks like a button is an `<a>` with `buttonVariants`, not `<Button render>`.

## What's new

A pull request that a user can notice adds `src/data/updates/<its number>.json`. The number exists once the draft pull request is open.

```json
{
  "date": "2026-12-25",
  "notes": [
    {
      "kind": "improved",
      "title": "Know when nobody answered",
      "detail": "If nobody answers your offer in 10 minutes, you now hear exactly that.",
      "href": "/docs/commands#when-it-did-not-arrive"
    }
  ]
}
```

- `date` is the day you expect to merge. `kind` is `new`, `improved`, `faster` or `fixed`. `href` is optional: where to read how to use it.
- Write for somebody who has never seen the code. The title says what they can do now, or what works now. One change is one note, even when it took five pull requests.
- Say where it works if it is not everywhere, and when it is an experiment or off by default.
- `faster` needs a measurement. Name the machine.
- Tests, refactors, CI and documents about them get no note.

`src/lib/updates.ts` owns the format, and a broken or repeated note stops the build. The page, its Markdown twin and the picture come from these files. The drops in the air come from the open items in `src/data/status.ts`. `src/components/updates/water-scene.ts` draws the water with WebGL 2; without it, the flat picture in `water.astro` stays. Merging deploys the site, which publishes the note.

## Design rules

One look for each job, so that a reader learns it once.

**Each page has one loudest thing: the answer to the question that brought the reader.** Everything else is quieter.

| Page | Loudest |
| --- | --- |
| / | The picture of four programs with the same PeerDrop block, beside the headline |
| /build | "What are you building?", the list of routes |
| /how-it-works | The two apps cut open, with the same PeerDrop layer |
| /compare | The overview of eight projects |
| /why | Today, against the same layer in each app |
| /features | The three layers: always, agreed, optional |
| /performance | The first throughput chart |
| /agents | The flow from a command to the next step |
| /security | "No outside security review yet" |
| /status | The list of what version 2.0 promises |
| /whats-new | The newest ripple, in the picture of the water |
| /docs | The three steps of the quick start |

| Part | Rule |
| --- | --- |
| Grid | `max-w-7xl`, 16 px margins on a phone and 24 px from `sm`. Text beside a figure, code or table: `22rem` and the rest, or two halves. One column below `lg` |
| Space | Steps of 8 px. 24 to 32 px from a heading to its content, 64 to 80 px between sections. Text stays within `max-w-2xl` or `max-w-3xl` |
| Type | Page title 36/48 px, section 24/30, item 18 or 16 semibold, text 16 on 28, small 14 on 24. Mono is for code, file names and measured values |
| Eyebrow | Only on the home page, where it says "Open protocol · v2.0" |
| Card (border and fill) | The whole thing can be pressed, or it is one figure: a chart, a code block, the agent prompt. A block of text gets a line above it, not a box |
| Dashed border | Not part of PeerDrop, or off by default |
| Blue fill | The one main button, and the PeerDrop layer in a picture. Nothing else |
| Icon | It names a kind of program to choose, or a state (tick, dashed ring, question mark, triangle). It never decorates a heading, and a state always has words beside it |
| Logo | A real project's own logo, beside its name, in a picture of several projects. Saved in `public/logos/`, so a page loads nothing from another site |
| Link | In a sentence: `text-link`, underlined. On its own line: `action-link`. Where a fact comes from: `source-link`. "→" stays on the site, "↗" leaves it, "↓" and "↑" move on this page |
| Fold | `<details class="fold">` for detail that does not change the reader's decision. A limit or warning that does stays open |
| Motion | None, apart from the colour change on hover. One exception: the water on /whats-new. It has a pause button, stops out of sight, and is a still picture with a reduced motion setting |

In a picture, each program has its own PeerDrop block and lines run from block to block. Test readers took one joined bar for a server in the middle. To test a picture, hide the words around it and ask two people, or agents that have not seen the site, what it says.

## Deploy

Pull requests build the site in the `site` job of `.github/workflows/check.yml`. `.github/workflows/site.yml` builds main and deploys it once the repository has the `CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID` secrets. Optional repository variables: `SITE_URL` (canonical links and sitemap) and `CF_BEACON_TOKEN` (Cloudflare Web Analytics, no cookies). To deploy by hand: `pnpm deploy`.

The site lives at https://peerdrop.usewaft.app, a custom domain of the `peerdrop-site` Worker. Pages at its old `workers.dev` address redirect there (`worker/index.js`). Files such as `/llms.txt` still answer at both, because they are served without the script.
