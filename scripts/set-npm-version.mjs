#!/usr/bin/env node
"use strict";

// Menyamakan versi paket npm dengan versi rilis.
// Pemakaian: node scripts/set-npm-version.mjs v0.1.0

import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const raw = process.argv[2];
if (!raw) {
  console.error("Pemakaian: node scripts/set-npm-version.mjs <versi>");
  process.exit(1);
}
const version = raw.replace(/^v/, "");
if (!/^\d+\.\d+\.\d+/.test(version)) {
  console.error(`Versi tidak valid: ${version}. Rilis npm harus dari tag v*`);
  process.exit(1);
}

const launcherPath = join(import.meta.dirname, "..", "npm/package.json");
const pkg = JSON.parse(readFileSync(launcherPath, "utf8"));
pkg.version = version;
writeFileSync(launcherPath, JSON.stringify(pkg, null, 2) + "\n");

console.log(`Versi npm diset ke ${version}`);
