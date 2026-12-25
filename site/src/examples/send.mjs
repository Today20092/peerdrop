// node send.mjs inbox.secret job-42 report.pdf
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

// "check" and "retry" are safe to run by yourself, with the same id.
for (let i = 0; i < 5; i++) {
  if (reply.reason === "paused") break // somebody paused it on purpose
  if (!["check", "retry"].includes(reply.recovery)) break
  await sleep(5000)
  reply = await peerdrop(reply.recovery, "--", reply.id)
}

if (reply.ok) console.log("Saved by the receiver")
else if (reply.recovery === "confirm_copy")
  console.log("Ask the user: sending again may make a second copy")
else console.log("Not delivered:", reply.reason ?? reply.state)
process.exitCode = reply.ok ? 0 : 1
