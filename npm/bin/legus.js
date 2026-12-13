#!/usr/bin/env node
"use strict";

// Shim tipis: cari binary sesuai platform lalu jalankan dengan stdio penuh
// agar TUI, warna, dan Ctrl+C bekerja seperti memanggil binary langsung.

const { spawnSync } = require("node:child_process");

const exe = process.platform === "win32" ? "legus.exe" : "legus";
const pkg = `@wahanggaaa/legus-${process.platform}-${process.arch}`;

function findBinary() {
  if (process.env.LEGUS_BINARY) return process.env.LEGUS_BINARY;
  try {
    return require.resolve(`${pkg}/${exe}`);
  } catch {
    return null;
  }
}

const bin = findBinary();
if (!bin) {
  console.error(`legus: binary untuk ${process.platform}/${process.arch} tidak ditemukan.`);
  console.error(`Paket "${pkg}" tidak terpasang.`);
  console.error("Platform yang sudah didukung: win32-x64.");
  console.error("Alternatif: pasang dari sumber dengan `cargo install --git`.");
  process.exit(1);
}

const result = spawnSync(bin, process.argv.slice(2), { stdio: "inherit" });
if (result.error) {
  console.error(`legus: gagal menjalankan ${bin}: ${result.error.message}`);
  process.exit(1);
}
process.exit(result.signal ? 1 : (result.status ?? 1));
