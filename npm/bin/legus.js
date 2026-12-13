#!/usr/bin/env node
"use strict";

// Shim tipis: temukan binary legus lalu jalankan dengan stdio penuh agar TUI,
// warna, dan Ctrl+C bekerja seperti memanggil binary langsung.
//
// Binary Windows dibundel langsung di paket ini (legus.exe). Bentuk paket per
// platform terpisah ditunda sampai npm menerima nama tambahan.

const { spawnSync } = require("node:child_process");
const path = require("node:path");

const exe = process.platform === "win32" ? "legus.exe" : "legus";

function findBinary() {
  const candidates = [
    process.env.LEGUS_BINARY,
    path.join(__dirname, "..", exe),
    // Bentuk lama: paket platform terpisah.
    (() => {
      try {
        return require.resolve(`leguscode-${process.platform}-${process.arch}/${exe}`);
      } catch {
        return null;
      }
    })(),
  ].filter(Boolean);

  for (const candidate of candidates) {
    try {
      require("node:fs").accessSync(candidate);
      return candidate;
    } catch {
      // lanjut ke kandidat berikutnya
    }
  }
  return null;
}

const bin = findBinary();
if (!bin) {
  console.error(`legus: binary untuk ${process.platform}/${process.arch} tidak ditemukan.`);
  console.error("Paket ini hanya berisi binary Windows x64.");
  console.error("Platform lain: pasang dari sumber dengan `cargo install --git`.");
  process.exit(1);
}

const result = spawnSync(bin, process.argv.slice(2), { stdio: "inherit" });
if (result.error) {
  console.error(`legus: gagal menjalankan ${bin}: ${result.error.message}`);
  process.exit(1);
}
process.exit(result.signal ? 1 : (result.status ?? 1));
