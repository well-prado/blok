#!/usr/bin/env node
// Runs the blokctl binary of this machine, which npm installed beside this package.
"use strict";

const { spawn } = require("node:child_process");
const { constants } = require("node:os");
const { dirname, join } = require("node:path");

const PLATFORMS = {
  "darwin arm64": "@blokjs/blokctl-darwin-arm64",
  "darwin x64": "@blokjs/blokctl-darwin-x64",
  "linux arm64": "@blokjs/blokctl-linux-arm64",
  "linux x64": "@blokjs/blokctl-linux-x64",
  "win32 x64": "@blokjs/blokctl-win32-x64",
};

function fail(message) {
  console.error(`blokctl: ${message}`);
  process.exit(1);
}

function isMusl() {
  return process.platform === "linux" && !process.report?.getReport().header.glibcVersionRuntime;
}

function binary() {
  const name = PLATFORMS[`${process.platform} ${process.arch}`];
  if (!name) {
    fail(`there is no BLOK binary for ${process.platform} on ${process.arch}. On Windows with ARM, use Node.js for x64.`);
  }
  if (isMusl()) {
    fail("there is no BLOK binary for Alpine (musl) yet. Use an image with glibc, such as node:22-slim.");
  }
  try {
    const folder = dirname(require.resolve(`${name}/package.json`));
    return join(folder, "bin", process.platform === "win32" ? "blokctl.exe" : "blokctl");
  } catch {
    fail(`${name} is not installed. npm leaves it out with --omit=optional or --no-optional: install again without it.`);
  }
}

const child = spawn(binary(), process.argv.slice(2), {
  stdio: "inherit",
  env: { ...process.env, BLOKCTL_NPM: "1" },
});

// Ctrl-C reaches both; this one waits, so the terminal comes back once blokctl has stopped its workers.
process.on("SIGINT", () => {});
for (const signal of ["SIGTERM", "SIGHUP"]) {
  process.on(signal, () => child.kill(signal));
}
child.on("error", (error) => fail(`could not start: ${error.message}`));
child.on("exit", (code, signal) => process.exit(code ?? 128 + (constants.signals[signal] ?? 0)));
