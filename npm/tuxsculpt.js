#!/usr/bin/env node
// Starts the tuxsculpt program for this computer. npm installs it from its own package, which it
// picks by operating system and processor.
"use strict";

const { spawn } = require("node:child_process");
const { constants } = require("node:os");

const PACKAGES = {
  "linux-x64": "@tuxsculpt/linux-x64-musl",
  "linux-arm64": "@tuxsculpt/linux-arm64-musl",
  "win32-x64": "@tuxsculpt/win32-x64",
  "win32-arm64": "@tuxsculpt/win32-arm64",
  "darwin-x64": "@tuxsculpt/darwin-x64",
  "darwin-arm64": "@tuxsculpt/darwin-arm64",
};
/** tuxsculpt's own exit code for a computer it doesn't work on. */
const UNSUPPORTED = 7;

function fail(message) {
  console.error(message);
  process.exit(UNSUPPORTED);
}

function findProgram() {
  const computer = `${process.platform}-${process.arch}`;
  const name = PACKAGES[computer];
  if (!name) {
    fail(`tuxsculpt doesn't run on this computer (${computer}) yet.`);
  }
  const file = process.platform === "win32" ? "tuxsculpt.exe" : "tuxsculpt";
  try {
    return require.resolve(`${name}/${file}`);
  } catch {
    return fail(
      `The package ${name} is missing. Install tuxsculpt again, without "--omit=optional" or "--no-optional".`,
    );
  }
}

const child = spawn(findProgram(), process.argv.slice(2), { stdio: "inherit" });
// A terminal sends these to both, for Ctrl+C and when it's closed. tuxsculpt then finishes its step, so
// this has to wait for it, and passing them on would count as a second request, which stops the step too.
for (const signal of ["SIGINT", "SIGHUP"]) {
  process.on(signal, () => {});
}
// This one only reaches this program.
process.on("SIGTERM", () => child.kill("SIGTERM"));
child.on("error", (error) => {
  console.error(`Couldn't start tuxsculpt: ${error.message}.`);
  process.exit(1);
});
child.on("exit", (code, signal) => {
  process.exit(code ?? 128 + constants.signals[signal]);
});
