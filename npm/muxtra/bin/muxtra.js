#!/usr/bin/env node
// The `muxtra` command from npm. The command itself is a native program,
// shipped in one small package per platform (@muxtra/darwin-arm64,
// @muxtra/darwin-x64, @muxtra/linux-x64). npm installs only the one for
// this computer; this file finds it and runs it.
"use strict";

const { spawnSync } = require("child_process");

const platforms = {
  "darwin-arm64": "@muxtra/darwin-arm64",
  "darwin-x64": "@muxtra/darwin-x64",
  "linux-x64": "@muxtra/linux-x64",
};

const key = `${process.platform}-${process.arch}`;
const pkg = platforms[key];
if (!pkg) {
  console.error(
    `Muxtra has no build for this computer (${key}). It runs on Macs and on 64-bit Intel Linux.`
  );
  process.exit(1);
}

let bin;
try {
  bin = require.resolve(`${pkg}/bin/muxtra`);
} catch {
  console.error(
    `The Muxtra program for this computer (${pkg}) is missing. Install again with \`npm install -g muxtra\`, and leave optional dependencies on (no --omit=optional).`
  );
  process.exit(1);
}

const result = spawnSync(bin, process.argv.slice(2), { stdio: "inherit" });
if (result.error) {
  console.error(`Could not start ${bin}: ${result.error.message}`);
  process.exit(1);
}
if (result.signal) {
  process.kill(process.pid, result.signal);
}
process.exit(result.status === null ? 1 : result.status);
