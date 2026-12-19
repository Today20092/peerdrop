#!/usr/bin/env node
const { spawnSync } = require("node:child_process");
const { join } = require("node:path");
const { existsSync } = require("node:fs");
const platform = process.platform + "-" + process.arch;
const exe = join(__dirname, platform, "PeerDrop Check" + (process.platform === "win32" ? ".exe" : ""));
if (!existsSync(exe)) {
  console.error("This package does not include a kit for " + platform + ".");
  process.exit(1);
}
const result = spawnSync(exe, process.argv.slice(2), { stdio: "inherit" });
if (result.error) console.error("Could not launch the native PeerDrop check.");
process.exitCode = result.status ?? 1;
