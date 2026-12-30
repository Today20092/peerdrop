import { randomUUID } from "node:crypto"
import { transfer } from "peerdrop-local"

const [op, link, path] = process.argv.slice(2)
if (op !== "send" && op !== "fetch") throw new Error("Use send or fetch")

const base = {
  executable: process.env.PEERDROP_CLI,
  home: process.env.PEERDROP_HOME,
  id: "job-" + randomUUID(),
}
const job =
  op === "send" ? { op, source: path, link } : { op, into: path, link }
const outcome = await transfer({ ...base, ...job })
if (outcome === "saved") {
  const confirmation = await transfer({ ...base, op: "check" })
  if (confirmation !== "arrived") throw new Error("Missing confirmation")
  console.log("arrived: true")
} else if (outcome === "declined") {
  console.log("arrived: false")
  process.exitCode = 3
} else if (outcome === "cancelled") {
  console.log(outcome)
  process.exitCode = 7
} else if (outcome === "link_damaged") {
  console.log(outcome)
  process.exitCode = 1
} else {
  console.error(outcome, base.id)
  process.exitCode = 1
}
