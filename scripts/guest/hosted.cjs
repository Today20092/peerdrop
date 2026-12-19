#!/usr/bin/env node
// npm selects the platform. Verify the launcher before executing any package code.
const { spawnSync } = require("node:child_process");
const { createHash } = require("node:crypto");
const { dirname, join } = require("node:path");
const { readFileSync } = require("node:fs");
const target = process.platform + "-" + process.arch;
const expected = require("./launchers.json")[target];
let exe;
try {
  const root = dirname(require.resolve("peerdrop-check-" + target + "/package.json"));
  exe = join(root, "PeerDrop Check" + (process.platform === "win32" ? ".exe" : ""));
  if (createHash("sha256").update(readFileSync(exe)).digest("hex") !== expected) throw Error();
} catch {
  console.error("Cannot verify the kit for " + target + ". Download the standalone kit from the test page.");
  process.exit(1);
}
const run = spawnSync(exe, process.argv.slice(2), { stdio: "inherit" });
if (run.error) console.error("Could not launch the native PeerDrop check.");
process.exitCode = run.status ?? 1;
