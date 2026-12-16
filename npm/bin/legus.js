#!/usr/bin/env node
"use strict";

// Shim tipis: pilih biner sesuai platform lalu jalankan dengan stdio penuh
// agar TUI, warna, dan Ctrl+C bekerja seperti memanggil binary langsung.

const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");

// Windows memakai legus.exe (static CRT); Linux memakai legus (static musl).
const exe = process.platform === "win32" ? "legus.exe" : "legus";

function findBinary() {
  const candidates = [
    process.env.LEGUS_BINARY,
    path.join(__dirname, "..", exe),
  ].filter(Boolean);

  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) return candidate;
  }
  return null;
}

const bin = findBinary();
if (!bin) {
  console.error(`legus: binary untuk ${process.platform}/${process.arch} tidak ditemukan.`);
  console.error("Paket ini berisi biner Windows x64 dan Linux x64.");
  console.error("Platform lain: pasang dari sumber dengan `cargo install --git`.");
  process.exit(1);
}

const result = spawnSync(bin, process.argv.slice(2), { stdio: "inherit" });
if (result.error) {
  console.error(`legus: gagal menjalankan ${bin}: ${result.error.message}`);
  process.exit(1);
}
process.exit(result.signal ? 1 : (result.status ?? 1));
