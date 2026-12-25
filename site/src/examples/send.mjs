// node send.mjs inbox.secret nightly-report-2026-12-25 report.pdf
import { execFile } from "node:child_process"
import { setTimeout as sleep } from "node:timers/promises"
import { promisify } from "node:util"

const run = promisify(execFile)

// No shell: every argument stays one argument.
async function peerdrop(...args) {
  try {
    const { stdout } = await run("peerdrop", args, { maxBuffer: Infinity })
    return JSON.parse(stdout)
  } catch (error) {
    if (!error.stdout) throw error // it did not start
    return JSON.parse(error.stdout) // a failure prints JSON too
  }
}

const [linkFile, id, ...files] = process.argv.slice(2)
let reply = await peerdrop("send", "--to", linkFile, "--id", id, "--", ...files)

// The files are not the ones this id stands for. Did those arrive?
const changed = reply.reason === "source_changed"
if (changed) reply = await peerdrop("check", "--", id)

// "check" and "retry" are safe to run by yourself, with the same id.
// If the receiver is off, one attempt can take 96 s, so this can take 10 minutes.
for (let i = 0; i < 5; i++) {
  if (reply.reason === "paused") break // somebody paused it on purpose
  if (!["check", "retry"].includes(reply.recovery)) break
  await sleep(5000)
  reply = await peerdrop(reply.recovery, "--", reply.id)
}

const delivered = reply.ok && !changed
if (delivered) console.log("Saved by the receiver")
else if (reply.ok)
  console.log(
    "This id arrived earlier. A file was rewritten since. Sent nothing now"
  )
else if (reply.recovery === "confirm_copy")
  console.log("Ask the user: sending again may make a second copy")
else
  console.log(
    "Not delivered:",
    reply.reason ?? reply.state,
    reply.message ?? ""
  )
process.exitCode = delivered ? 0 : 1
