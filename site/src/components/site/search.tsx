import { FileTextIcon, SearchIcon } from "lucide-react"
import * as React from "react"

import { Button } from "@/components/ui/button"
import {
  Command,
  CommandEmpty,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Kbd } from "@/components/ui/kbd"

type Hit = { url: string; title: string; excerpt: string }

type Pagefind = {
  debouncedSearch: (
    q: string,
    opts?: object,
    ms?: number
  ) => Promise<{
    results: {
      data: () => Promise<{
        url: string
        excerpt: string
        meta: { title?: string }
      }>
    }[]
  } | null>
}

let pagefind: Promise<Pagefind | null> | undefined
function loadPagefind() {
  // The index exists only in the built site: `pnpm build` writes it.
  pagefind ??= import(/* @vite-ignore */ `${"/pagefind/pagefind.js"}`).catch(
    () => null
  )
  return pagefind
}

/** Site search over the built pages, opened with Ctrl K, ⌘K or /. */
export function Search() {
  const [open, setOpen] = React.useState(false)
  const [query, setQuery] = React.useState("")
  const [hits, setHits] = React.useState<Hit[]>([])
  const [state, setState] = React.useState<
    "idle" | "loading" | "ready" | "missing"
  >("idle")

  React.useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const typing =
        e.target instanceof HTMLElement &&
        e.target.closest("input, textarea, [contenteditable]")
      if (
        (e.key === "k" && (e.metaKey || e.ctrlKey)) ||
        (e.key === "/" && !typing)
      ) {
        e.preventDefault()
        setOpen(true)
      }
    }
    window.addEventListener("keydown", onKey)
    return () => window.removeEventListener("keydown", onKey)
  }, [])

  React.useEffect(() => {
    if (!open) return
    let stale = false
    const run = async () => {
      const pf = await loadPagefind()
      if (!pf) return setState("missing")
      if (!query.trim()) {
        setHits([])
        return setState("idle")
      }
      setState("loading")
      const search = await pf.debouncedSearch(query, {}, 200)
      if (!search || stale) return
      const data = await Promise.all(
        search.results.slice(0, 8).map((r) => r.data())
      )
      if (stale) return
      setHits(
        data.map((d) => ({
          url: d.url.replace(/\.html$/, ""),
          title: d.meta.title ?? d.url,
          excerpt: d.excerpt,
        }))
      )
      setState("ready")
    }
    void run()
    return () => {
      stale = true
    }
  }, [query, open])

  return (
    <>
      <Button
        variant="outline"
        className="w-9 justify-center px-0 text-muted-foreground @min-[40rem]:w-56 @min-[40rem]:justify-between @min-[40rem]:px-2.5"
        onClick={() => setOpen(true)}
      >
        <span className="flex items-center gap-2">
          <SearchIcon data-icon="inline-start" />
          <span className="sr-only @min-[40rem]:not-sr-only">Search docs</span>
        </span>
        <Kbd className="hidden @min-[40rem]:inline-flex">Ctrl K</Kbd>
      </Button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent
          className="top-[15%] translate-y-0 overflow-hidden p-0 sm:max-w-xl"
          showCloseButton={false}
        >
          <DialogHeader className="sr-only">
            <DialogTitle>Search the site</DialogTitle>
            <DialogDescription>
              Type to search the documentation and pages.
            </DialogDescription>
          </DialogHeader>
          <Command
            filter={false}
            onQueryChange={(q: string) => setQuery(q)}
            onAction={(value: string) => {
              setOpen(false)
              window.location.href = value
            }}
          >
            <CommandInput placeholder="Search the docs, the spec and the guides" />
            <CommandEmpty>
              {({ empty }: { empty: boolean }) =>
                !empty
                  ? null
                  : state === "missing"
                    ? "Search works in the built site. Run pnpm build, then pnpm preview."
                    : state === "ready"
                      ? `Nothing matches “${query}”.`
                      : state === "loading"
                        ? "Searching…"
                        : "Try “resume”, “token” or “route policy”."
              }
            </CommandEmpty>
            <CommandList className="max-h-[min(60vh,28rem)]">
              {hits.map((hit) => (
                <CommandItem
                  key={hit.url}
                  value={hit.url}
                  label={hit.title}
                  className="items-start py-2.5"
                >
                  <FileTextIcon className="mt-0.5" />
                  <span className="flex min-w-0 flex-col gap-0.5">
                    <span className="font-medium">{hit.title}</span>
                    <span
                      className="line-clamp-2 text-xs text-muted-foreground [&_mark]:bg-transparent [&_mark]:font-semibold [&_mark]:text-foreground"
                      dangerouslySetInnerHTML={{ __html: hit.excerpt }}
                    />
                  </span>
                </CommandItem>
              ))}
            </CommandList>
          </Command>
        </DialogContent>
      </Dialog>
    </>
  )
}
