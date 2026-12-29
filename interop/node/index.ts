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
  | "unsupported"
  | "failed"
  | "unconfirmed"

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function run(
  executable: string,
  args: string[]
): Promise<{ code: unknown; text: string }> {
  const limits =
    args[0] === "describe"
      ? { timeout: 10000, maxBuffer: 1048576 }
      : { maxBuffer: 65536 }
  return new Promise((resolve) => {
    const child = execFile(
      executable,
      args,
      { encoding: "utf8", windowsHide: true, ...limits },
      (error, text) => resolve({ code: error ? error.code : 0, text })
    )
    child.stdin?.end()
  })
}

// Version 0.1 also speaks v1 JSON but can offer a send on a fetch link.
async function support(
  executable: string
): Promise<"supported" | "unsupported" | "unconfirmed"> {
  const { code, text } = await run(executable, ["describe"])
  if (code !== 0) return "unconfirmed"
  try {
    const row: unknown = JSON.parse(text)
    if (
      !isRecord(row) ||
      row.ok !== true ||
      typeof row.v !== "number" ||
      typeof row.version !== "string"
    )
      return "unconfirmed"
    return row.v === 1 &&
      (row.version === "2.0.0" || /^0\.2\.(0|[1-9]\d*)$/.test(row.version))
      ? "supported"
      : "unsupported"
  } catch {
    return "unconfirmed"
  }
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
  // Check each time. An upgrade or rollback can replace the command at the same path.
  const status = await support(executable)
  if (status !== "supported") return status
  const { code, text } = await run(executable, args)
  try {
    return receipt(text, code, job)
  } catch {
    return "unconfirmed"
  }
}
