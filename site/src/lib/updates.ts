/**
 * The What's new feed: one JSON file for each pull request that a user can
 * notice, named by its number. This module owns the format. A broken note
 * throws, which stops the build.
 */
export const noteKinds = {
  new: "New",
  improved: "Improved",
  faster: "Faster",
  fixed: "Fixed",
} as const
export type Kind = keyof typeof noteKinds

export type Note = {
  kind: Kind
  title: string
  detail: string
  /** Where to read how to use it: a page of this site, or https. */
  href?: string
  pr: number
}
export type Day = { date: string; notes: Note[] }

const order = Object.keys(noteKinds)
const fields = ["kind", "title", "detail", "href"]
const isDate = (s: unknown): s is string =>
  typeof s === "string" &&
  /^\d{4}-\d{2}-\d{2}$/.test(s) &&
  new Date(`${s}T00:00:00Z`).toJSON()?.startsWith(s) === true
const isText = (s: unknown): s is string =>
  typeof s === "string" && s.trim() !== ""

/** Days, newest first. In a day: new things first, fixes last. */
export function readUpdates(files: Record<string, unknown>): Day[] {
  const days = new Map<string, Note[]>()
  const titles = new Set<string>()
  for (const [path, content] of Object.entries(files)) {
    const fail = (why: string) => {
      throw new Error(`What's new: ${path}: ${why}`)
    }
    const pr = Number(/(?:^|\/)([1-9]\d*)\.json$/.exec(path)?.[1])
    if (!pr) fail("name the file by its pull request, such as 126.json")
    const { date, notes } = (content ?? {}) as Record<string, unknown>
    if (!isDate(date)) return fail("date must be a real YYYY-MM-DD")
    if (!Array.isArray(notes) || !notes.length) return fail("has no notes")
    for (const note of notes as Record<string, unknown>[]) {
      const { kind, title, detail, href } = note
      const extra = Object.keys(note).find((k) => !fields.includes(k))
      if (extra) fail(`unknown field "${extra}"`)
      if (!isText(kind) || !order.includes(kind))
        fail(`kind must be one of ${order.join(", ")}`)
      if (!isText(title) || !isText(detail))
        return fail("each note needs a title and a detail")
      if (href !== undefined && !(isText(href) && /^(\/|https:)/.test(href)))
        fail("href must start with / or https:")
      if (titles.has(title)) fail(`"${title}" is already in another note`)
      titles.add(title)
      const day = days.get(date) ?? []
      day.push({ ...(note as Omit<Note, "pr">), pr })
      days.set(date, day)
    }
  }
  return [...days]
    .sort(([a], [b]) => b.localeCompare(a))
    .map(([date, notes]) => ({
      date,
      notes: notes.sort(
        (a, b) => order.indexOf(a.kind) - order.indexOf(b.kind) || a.pr - b.pr
      ),
    }))
}
