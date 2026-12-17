# Leguscode

CLI agent coding berbahasa Rust. Satu agent loop, banyak provider LLM.

## Fitur

- Agent loop: prompt, LLM, tool, ulangi sampai jawaban final
- Tool bawaan: `read`, `write`, `edit`, `ls`, `grep` (rekursif), `glob`, `git`, `bash`, `todo`, `logs`, `webfetch`
- `edit` toleran indentasi: tidak perlu menyalin spasi dengan tepat
- `git` dibatasi pada status/diff/log/show/add/commit/branch/rev-parse
- `bash` butuh izin di preset breeze/gale; jawab `y`/`n` di TUI, `hurricane` melewati
- `todo` menyimpan daftar tugas di `.legus/todos.json`; `/todos` menampilkannya
- Path tool dibatasi ke direktori kerja; path absolut dan `..` ditolak
- Retry otomatis 3x untuk rate limit dan error sementara provider
- `AGENTS.md` dibaca dari akar folder sampai direktori kerja, plus
  `~/.config/legus/AGENTS.md`; `@import berkas.md` menambahkan berkas lain
- Preview diff setelah tulis/edit, dan `/undo` untuk membatalkan
- `@file` menyisipkan isi berkas langsung ke prompt
- Hitung token (dan biaya bila `price_in`/`price_out` diisi)
- `legus sessions` mengelola riwayat; `--continue` melanjutkan sesi terakhir
- Riwayat percakapan disimpan di SQLite (`legus.db`)
- Mode plan (hanya membaca) dan build (boleh mengubah), `tab` di TUI atau
  `--plan` di CLI. Mode plan menolak write/edit/bash.
- Preset izin `breeze` (tanya semua), `gale` (bawaan: edit bebas, shell tanya),
  `hurricane` (tanpa tanya, path boleh keluar folder). CLI: `--permissions`.
- Antrean prompt: Enter saat agen berjalan menyimpannya, dijalankan setelah selesai.
- Proses latar: `bash` dengan `background: true` mengembalikan pid; output dibaca
  lewat tool `logs`.
- Konfirmasi izin sebelum write/edit/bash dari TUI, dengan panel `y/n`.
- Sidebar sesi di kiri, `ctrl+b` membuka/menutup.
- Pilihan warna aksen (biru, ungu, hijau, oranye, merah) dari pengaturan.
- Render markdown ringan: **tebal**, `kode`, `# judul`, dan blok kode berpagar.
- Setiap jawaban diberi stempel `HH:MM · durasi` di bawahnya.
- Pengaturan di TUI: tambah/hapus provider, pilih model dari daftar provider,
  ubah provider aktif, default, max iterasi, timeout, dan harga per provider. Semua menulis `legus.json`
  tanpa perlu restart.
- TUI minimal: wordmark, satu kotak prompt, kolom chat selebar kotak.
  Prompt ditandai balok biru di kiri, jawaban model polos tanpa label peran.
- Provider: OpenAI-compatible (OpenAI, Groq, OpenRouter, Ollama, NVIDIA, dll.) dan Anthropic

## Instalasi

### Windows (dua cara)

Paket npm berisi biner Windows x64 dan Linux x64. Pilih salah satu:

Cara 1, npm langsung:

```powershell
npm install -g leguscode
legus --help
```

Cara 2, skrip PowerShell (pembungkus npm: memeriksa Node 18+, memasang paket,
lalu menjalankan `legus --version`):

```powershell
irm https://raw.githubusercontent.com/rajadosa666/Leguscode/main/scripts/install.ps1 | iex
```

Tanpa install global: `npx leguscode --help`.

Butuh Node.js 18 atau lebih baru. Tidak perlu admin: npm global di Windows
menulis ke `%APPDATA%\npm`. Arsitektur lain (mis. ARM) pasang dari sumber.

### Dari sumber (semua platform)

```sh
cargo install --git https://github.com/rajadosa666/Leguscode --bin legus
```

Butuh toolchain Rust. Di Windows perlu Visual Studio Build Tools dengan
workload "Desktop development with C++" karena SQLite dikompilasi dari sumber.

## Konfigurasi

Buat `legus.json` di direktori kerja:

```json
{
  "providers": {
    "groq": {
      "type": "OpenAICompatible",
      "base_url": "https://api.groq.com/openai/v1",
      "api_key": "gsk_...",
      "model": "openai/gpt-oss-120b",
      "timeout_secs": 60
    },
    "claude": {
      "type": "Anthropic",
      "base_url": "https://api.anthropic.com/v1",
      "api_key": "sk-ant-...",
      "model": "claude-sonnet-4-20250514"
    }
  },
  "default_provider": "groq",
  "max_iterations": 10,
  "max_context_tokens": 100000,
  "compact_at_percent": 80,
  "lsp": {
    "rust": { "command": "rust-analyzer" }
  },
  "mcp": {
    "servers": {
      "fs": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."] },
      "remote": {
        "url": "https://contoh.example/mcp",
        "headers": { "Authorization": "Bearer token" }
      }
    }
  }
}
```

Field `type` wajib: `OpenAICompatible` atau `Anthropic`.
`timeout_secs`, `max_iterations`, `max_context_tokens`, `compact_at_percent`,
`lsp`, dan `mcp` opsional. Server MCP bisa berupa proses stdio (`command`,
`args`, `env`) atau endpoint HTTP (`url`, `headers`). Tool MCP muncul sebagai
`mcp__<server>__<tool>` dan hanya ditawarkan di mode build; pemakaian pertama
tiap server meminta izin (kecuali preset `hurricane`). Bila server mengiklankan
resources atau prompts, tersedia pula `mcp__<server>__list_resources`,
`__read_resource`, `__list_prompts`, `__get_prompt`. Server MCP dijalankan sekali
saat TUI mulai dan dipakai ulang untuk semua prompt; prosesnya dimatikan saat
keluar. Pagination `nextCursor`
diikuti otomatis dan notifikasi `list_changed` memicu muat ulang daftar tool. Isi `lsp` hanya bila server bahasanya terpasang; tanpa itu
tool LSP menjawab bahwa server belum diatur. Riwayat diringkas otomatis saat pemakaian melewati
`compact_at_percent` (bawaan 80) dari `max_context_tokens` (bawaan 100000).

`permission` opsional: `allow`, `ask`, atau `deny` per nama tool, pola argumen
(`bash:git *`, `edit:src/*`), atau per server MCP (`mcp:<nama>`). Aturan menang
atas preset: `allow` melewati pertanyaan, `deny` menolak tanpa bertanya. Izin
yang disetujui diingat selama satu permintaan berjalan untuk kunci aturan yang
sama, jadi perintah berulang tidak ditanya lagi.

`hooks` opsional: perintah shell untuk `pretool`, `posttool`, dan `stop`.
Hook menerima env `LEGUS_TOOL` dan `LEGUS_ARGS` (JSON); exit code 2 dari
`pretool` menolak panggilan tool, `posttool` menempelkan outputnya ke hasil
tool, dan `stop` berjalan setelah jawaban final.

```json
{
  "hooks": {
    "pretool": ["echo \"$LEGUS_TOOL\""],
    "posttool": ["cargo fmt --quiet"],
    "stop": ["echo selesai"]
  }
}
```

Tool `webfetch` mengambil halaman http(s) publik (localhost, `.local`, dan IP
privat ditolak), maksimal 200 KB. Perintah `bash` dijalankan tanpa variabel env
yang namanya mengandung KEY/TOKEN/SECRET/PASSWORD/CREDENTIAL; batas path hanya
berlaku untuk tool berkas, bukan untuk shell.

```json
{
  "permission": {
    "bash": "ask",
    "bash:git *": "allow",
    "write": "ask",
    "read": "allow"
  }
}
```

`legus.json` berisi API key, jadi sudah masuk `.gitignore`.

## Pemakaian

Legus hanya punya satu permukaan: TUI. Menjalankan `legus` tanpa argumen
langsung membuka layar percakapan.

```sh
legus                       # sesi baru
legus -p groq               # pilih provider awal
legus --continue            # lanjutkan sesi terakhir
legus --session s1          # buka sesi tertentu
legus --permissions hurricane
```

Tombol di dalam TUI:

```
ketik prompt, Enter kirim
shift+enter / ctrl+j   baris baru
@                      pilih berkas
/                      menu perintah
/settings              atur provider, model, izin, tampilan
/mcp                   daftar server MCP beserta status koneksinya
/sessions              daftar sesi
/mode breeze|gale|hurricane   preset izin
tab                    ganti mode plan/build
ctrl+b                 buka/tutup sidebar sesi
ctrl+k                 palette perintah
roda mouse             gulir; klik sidebar untuk pindah sesi
esc                    batalkan agen yang berjalan
pgup / pgdn / home / end   gulir riwayat
f1                     bantuan
ctrl+c                 keluar
```

Perintah yang dulu ada di CLI kini di TUI: `/undo` membatalkan perubahan berkas
terakhir, `/rewind` mengembalikan pesan ke sebelum permintaan terakhir,
`/new` memulai sesi baru.

Perintah khusus: taruh berkas Markdown di `.legus/commands/<nama>.md`, lalu
`/nama` menjalankan isinya sebagai prompt (argumen setelahnya ditambahkan di
belakang). Perintah itu ikut muncul di palette `ctrl+k`. `/init` membuat
`AGENTS.md` awal dari isi direktori kerja.

`/compact` meringkas riwayat lebih awal, `/stats` menampilkan jumlah pesan,
token, dan biaya sesi, `/todos` menampilkan daftar tugas yang disimpan tool
`todo`.

## Non-interaktif

```sh
legus --print "ringkas README.md"
legus --print "cari semua todo" --json
```

Satu prompt tanpa TUI; jawaban ke stdout, pesan disimpan ke sesi yang sama
dengan TUI (`--session`, `--continue`). Preset izin tetap berlaku, dan tanpa
TUI `bash` hanya jalan di preset `hurricane`.

## Rilis

Rilis npm dipicu oleh tag `v*` (`npm-release.yml`). Tag dibuat otomatis:
setelah CI di `main` hijau, `auto-tag.yml` membandingkan versi di
`crates/legus-cli/Cargo.toml` dengan tag yang ada. Bila belum ada tag untuk
versi itu, tag dibuat dan rilis dimulai. Menaikkan versi = merilis.

Untuk merilis versi tertentu di luar alur itu, jalankan workflow **Tag rilis**
dari tab Actions; versi yang diisi harus sama dengan
`crates/legus-cli/Cargo.toml`. Paket diterbitkan setelah kedua biner (Windows
dan Linux) berhasil dibangun.

## Build

```sh
cargo build --release
cargo test
```

Binary ada di `target/release/legus`.

Windows:

```powershell
cargo build --release --target x86_64-pc-windows-msvc
.\target\x86_64-pc-windows-msvc\release\legus.exe --help
```

Linux statis (jalan di distro apa pun):

```sh
sudo apt-get install -y musl-tools
CC_x86_64_unknown_linux_musl=musl-gcc \
  cargo build --release --target x86_64-unknown-linux-musl
./target/x86_64-unknown-linux-musl/release/legus --help
```

## Uji manual

Belum ada build MSVC yang dijalankan dari lingkungan pengembangan utama, jadi
daftar ini wajib dicoba setelah `legus.exe` tersedia:

1. `legus.exe --help`
2. `legus.exe` — TUI terbuka, ketik prompt lalu Enter
3. `@` di kotak prompt — daftar berkas muncul, Tab/Enter memilih
4. `/help`, `/status`, `/mcp`, `/sessions`, `/mode plan`, `/undo`
5. `esc` saat agen berjalan — agen berhenti dan teks yang sudah tampil disimpan
6. Edit berkas berakhiran CRLF, pastikan akhir baris tidak berubah jadi LF
7. `ctrl+b` buka/tutup sidebar, klik satu sesi untuk berpindah
8. `npm i -g leguscode` lalu `legus` — shim memilih biner Windows/Linux

CI Windows (`.github/workflows/ci.yml`) menjalankan build dan test otomatis.
Rilis npm dipicu oleh tag `v*` lewat `.github/workflows/npm-release.yml`.

## Rencana

Belum dikerjakan:

- Input gambar: lampiran base64 ke pesan provider yang mendukung.
- Manifest Scoop/winget di repo terpisah.
