import assert from "node:assert/strict"
import { test } from "node:test"

import { readUpdates } from "./updates.ts"

const note = (title, kind = "new") => ({ kind, title, detail: "What it does." })
const file = (date, ...notes) => ({ date, notes })

test("days run newest first, and fixes come last in a day", () => {
  const days = readUpdates({
    "./updates/2.json": file("2026-12-15", note("b", "fixed"), note("a")),
    "./updates/9.json": file("2026-12-16", note("c")),
    "./updates/7.json": file("2026-12-15", note("d")),
  })
  assert.deepEqual(
    days.map((d) => [d.date, d.notes.map((n) => [n.title, n.pr])]),
    [
      ["2026-12-16", [["c", 9]]],
      [
        "2026-12-15",
        [
          ["a", 2],
          ["d", 7],
          ["b", 2],
        ],
      ],
    ]
  )
  assert.deepEqual(readUpdates({}), [])
})

test("a broken note stops the build", () => {
  const day = "2026-12-15"
  const broken = [
    [{ "./notes.json": file(day, note("a")) }, /name the file/],
    [{ "./1.json": file("2026-02-30", note("a")) }, /real YYYY/],
    [{ "./1.json": file("soon", note("a")) }, /real YYYY/],
    [{ "./1.json": file(day) }, /no notes/],
    [{ "./1.json": file(day, note("a", "chore")) }, /kind must/],
    [{ "./1.json": file(day, note(" ")) }, /title and a detail/],
    [{ "./1.json": file(day, { ...note("a"), link: "/" }) }, /unknown field/],
    [{ "./1.json": file(day, { ...note("a"), href: "docs" }) }, /href must/],
    [
      { "./1.json": file(day, note("a")), "./2.json": file(day, note("a")) },
      /already/,
    ],
  ]
  for (const [files, why] of broken)
    assert.throws(() => readUpdates(files), why)
})
