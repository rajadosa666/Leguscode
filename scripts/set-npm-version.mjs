#!/usr/bin/env node
"use strict";

// Menyamakan versi semua paket npm dengan versi rilis.
// Pemakaian: node scripts/set-npm-version.mjs v0.1.0

import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const raw = process.argv[2];
if (!raw) {
  console.error("Pemakaian: node scripts/set-npm-version.mjs <versi>");
  process.exit(1);
}
const version = raw.replace(/^v/, "");

const root = join(import.meta.dirname, "..");
const launcherPath = join(root, "npm/package.json");
const platformPath = join(root, "npm/platform/legus-win32-x64/package.json");

const launcher = JSON.parse(readFileSync(launcherPath, "utf8"));
launcher.version = version;
for (const dep of Object.keys(launcher.optionalDependencies ?? {})) {
  launcher.optionalDependencies[dep] = version;
}
writeFileSync(launcherPath, JSON.stringify(launcher, null, 2) + "\n");

const platform = JSON.parse(readFileSync(platformPath, "utf8"));
platform.version = version;
writeFileSync(platformPath, JSON.stringify(platform, null, 2) + "\n");

console.log(`Versi npm diset ke ${version}`);
