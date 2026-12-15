# Leguscode

CLI agent coding berbahasa Rust. Satu agent loop, banyak provider LLM.

## Fitur

- Agent loop: prompt, LLM, tool, ulangi sampai jawaban final
- Tool bawaan: `read`, `write`, `edit`, `ls`, `grep` (rekursif), `glob`, `git`, `bash`
- `edit` toleran indentasi: tidak perlu menyalin spasi dengan tepat
- `git` dibatasi pada status/diff/log/show/add/commit/branch/rev-parse
- `bash` butuh izin: `--allow-shell` di CLI, atau tekan `y` di TUI
- Path tool dibatasi ke direktori kerja; path absolut dan `..` ditolak
- Retry otomatis 3x untuk rate limit dan error sementara provider
- `AGENTS.md` di direktori kerja dibaca sebagai aturan proyek
- Preview diff setelah tulis/edit, dan `legus undo` untuk membatalkan
- `@file` menyisipkan isi berkas langsung ke prompt
- Hitung token (dan biaya bila `price_in`/`price_out` diisi)
- `legus sessions` mengelola riwayat; `--continue` melanjutkan sesi terakhir
- Riwayat percakapan disimpan di SQLite (`legus.db`)
- Mode plan (hanya membaca) dan build (boleh mengubah), `tab` di TUI atau
  `--plan` di CLI. Mode plan menolak write/edit/bash.
- Preset izin `breeze` (tanya semua), `gale` (bawaan: edit bebas, shell tanya),
  `hurricane` (tanpa tanya, path boleh keluar folder). CLI: `--permissions`.
- Antrean prompt: Enter saat agen berjalan menyimpannya, dijalankan setelah selesai.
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

### Windows (npm)

```powershell
npm install -g leguscode
legus --help
```

Tanpa install global: `npx leguscode --help`.

Butuh Node.js 18 atau lebih baru. Paket `leguscode` hanya berisi binary
Windows x64; platform lain belum didukung lewat npm.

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
  }
}
```

Field `type` wajib: `OpenAICompatible` atau `Anthropic`.
`timeout_secs`, `max_iterations`, `max_context_tokens`, `compact_at_percent`,
dan `lsp` opsional. Isi `lsp` hanya bila server bahasanya terpasang; tanpa itu
tool LSP menjawab bahwa server belum diatur. Riwayat diringkas otomatis saat pemakaian melewati
`compact_at_percent` (bawaan 80) dari `max_context_tokens` (bawaan 100000).

`legus.json` berisi API key, jadi sudah masuk `.gitignore`.

## Pemakaian

```sh
# satu prompt, lalu keluar
legus run -p groq "Baca README.md dan ringkas isinya"

# tampilkan teks secara streaming ke stderr
legus run -p groq --stream "Hitung 1 sampai 10"

# izinkan agent menjalankan perintah shell
legus run -p groq --allow-shell "jalankan cargo test"

# mode plan: hanya membaca, tidak mengubah berkas
legus run -p groq --plan "rencanakan refactor modul config"

# lanjutkan sesi yang sama
legus run -p groq --session s1 "Terima kasih"

# lanjutkan sesi terakhir tanpa menyebut ID
legus run -p groq --continue "lanjutkan pekerjaan tadi"

# sisipkan isi berkas langsung ke prompt
legus run -p groq "Ringkas @README.md"

# batalkan perubahan berkas terakhir
legus undo

# kembalikan percakapan ke sebelum permintaan terakhir (berkas tidak diubah)
legus rewind --session s1

# TUI interaktif — tanpa subcommand pun langsung terbuka
legus
legus -p groq --continue

# Layar awal: wordmark legus, kotak prompt, hint, dan status bar.
#   ketik prompt, Enter kirim
#   shift+enter / ctrl+j   baris baru
#   @                      pilih berkas (autocomplete)
#   /                      menu perintah
#   /settings              atur provider, model, dan tampilan
#   /sessions              daftar sesi, enter untuk membuka
#   ctrl+k                 palette perintah (cari dan jalankan)
#   ctrl+b                 tampilkan/sembunyikan sidebar sesi
#   roda mouse             gulir percakapan; klik sidebar untuk pindah sesi
#   tab                    ganti mode plan/build
#   /mode breeze|gale|hurricane   preset izin
#   esc                    batalkan agen yang berjalan
#   pgup / pgdn / home / end   gulir riwayat
#   f1                     bantuan
#   ctrl+c                 keluar

# kelola sesi
legus sessions
legus sessions -d s1
```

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

## Uji manual di Windows

Belum ada build MSVC yang dijalankan dari lingkungan pengembangan utama, jadi
daftar ini wajib dicoba setelah `legus.exe` tersedia:

1. `legus.exe --help`
2. `legus.exe run -p groq "Baca README.md"`
3. `legus.exe run -p groq "cari semua .rs"` — cek `glob` dengan pemisah `\`
4. `legus.exe run -p groq --allow-shell "dir"` — cek cabang `cmd /C`
5. `legus.exe run -p groq "git status"`
6. `legus.exe undo`
7. `legus.exe tui -p groq` — raw mode, PgUp/PgDn, `/help`
8. Edit berkas CRLF, pastikan akhir baris tidak berubah jadi LF

CI Windows (`.github/workflows/ci.yml`) menjalankan build dan test otomatis.
Rilis npm dipicu oleh tag `v*` lewat `.github/workflows/npm-release.yml`.

## Rencana

Lihat [docs/roadmap.md](docs/roadmap.md) untuk rencana fitur yang belum ada,
urutan pengerjaan, dan cara verifikasinya.
