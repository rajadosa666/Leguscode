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
- TUI interaktif dengan streaming teks
- Provider: OpenAI-compatible (OpenAI, Groq, OpenRouter, Ollama, NVIDIA, dll.) dan Anthropic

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
  "max_iterations": 10
}
```

Field `type` wajib: `OpenAICompatible` atau `Anthropic`.
`timeout_secs` dan `max_iterations` opsional.

`legus.json` berisi API key, jadi sudah masuk `.gitignore`.

## Pemakaian

```sh
# satu prompt, lalu keluar
legus run -p groq "Baca README.md dan ringkas isinya"

# tampilkan teks secara streaming ke stderr
legus run -p groq --stream "Hitung 1 sampai 10"

# izinkan agent menjalankan perintah shell
legus run -p groq --allow-shell "jalankan cargo test"

# lanjutkan sesi yang sama
legus run -p groq --session s1 "Terima kasih"

# lanjutkan sesi terakhir tanpa menyebut ID
legus run -p groq --continue "lanjutkan pekerjaan tadi"

# sisipkan isi berkas langsung ke prompt
legus run -p groq "Ringkas @README.md"

# batalkan perubahan berkas terakhir
legus undo

# TUI interaktif
legus tui -p groq
#   ketik prompt, Enter untuk kirim
#   PgUp/PgDn  gulir riwayat
#   Home       ke pesan paling awal
#   End        kembali ke pesan terbaru
#   Esc        keluar
#   /help      daftar perintah (/clear, /model <nama>, /quit)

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
