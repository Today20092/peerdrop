import { readUpdates } from "../lib/updates"

/** One file for each pull request. How to write one: site/README.md. */
export const updates = readUpdates(
  import.meta.glob("./updates/*.json", { eager: true, import: "default" })
)

export const longDate = (date: string) =>
  new Date(`${date}T00:00:00Z`).toLocaleDateString("en-GB", {
    day: "numeric",
    month: "long",
    year: "numeric",
    timeZone: "UTC",
  })
