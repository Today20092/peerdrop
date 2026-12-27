import { execFile } from "node:child_process"
import { isAbsolute } from "node:path"

export type Job = {
  executable: string
  home: string
  id: string
} & (
  | { op: "send"; source: string; link: string }
  | { op: "fetch"; into: string; link: string }
  | { op: "check" }
)

export type Outcome =
  | "saved"
  | "received"
  | "arrived"
  | "declined"
  | "cancelled"
  | "link_damaged"
  | "failed"
  | "unconfirmed"

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function receipt(text: string, code: unknown, { id, op }: Job): Outcome {
  const row: unknown = JSON.parse(text)
  if (
    !isRecord(row) ||
    row.v !== 1 ||
    row.ok !== (code === 0) ||
    ("id" in row && row.id !== id)
  ) {
    return "unconfirmed"
  }
  if (!row.ok) {
    if (code === 2 && row.reason === "link_damaged") return "link_damaged"
    if (code === 3 && row.reason === "user_declined") return "declined"
    if (code === 7 && row.reason === "cancelled") return "cancelled"
    return code === 2 ? "failed" : "unconfirmed"
  }
  if (row.id !== id || row.state !== "arrived") return "unconfirmed"
  if (op === "check" && !("items" in row)) return "arrived"
  if (!isRecord(row.items) || !isRecord(row.items.counts)) return "unconfirmed"
  const entries = Object.entries(row.items.counts)
  if (
    !entries.length ||
    !entries.every(
      ([name, n]) =>
        (name === "saved" || name === "received") &&
        typeof n === "number" &&
        Number.isSafeInteger(n) &&
        n > 0
    )
  )
    return "unconfirmed"
  return "received" in row.items.counts ? "received" : "saved"
}

// Keep the home and delivery ID. An uncertain exit is never permission to send again.
export async function transfer(job: Job): Promise<Outcome> {
  const { executable, home, op, id } = job
  if (
    ![executable, home].every(isAbsolute) ||
    !/^[a-z][a-z0-9-]{0,47}$/.test(id)
  ) {
    throw new TypeError("Invalid command, home or delivery ID")
  }
  const args = ["--home", home, op]
  if (op === "check") {
    args.push("--", id)
  } else {
    if (op !== "send" && op !== "fetch")
      throw new TypeError("Unknown operation")
    if (![job.link, op === "send" ? job.source : job.into].every(isAbsolute)) {
      throw new TypeError("Expected absolute paths")
    }
    args.push("--local", "--id", id, "--attempts", "1")
    if (op === "send")
      args.push("--protocol", "2", "--to", job.link, "--", job.source)
    else args.push("--from", job.link, "--into", job.into)
  }
  return new Promise((resolve) => {
    const child = execFile(
      executable,
      args,
      { encoding: "utf8", windowsHide: true, maxBuffer: 65536 },
      (error, stdout) => {
        try {
          resolve(receipt(stdout, error ? error.code : 0, job))
        } catch {
          resolve("unconfirmed")
        }
      }
    )
    child.stdin?.end()
  })
}
