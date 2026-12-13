# leguscode

CLI coding agent berbahasa Rust: agent loop, tool, sesi, dan TUI.

```powershell
npm install -g leguscode
legus --help
```

Tanpa install global:

```powershell
npx leguscode --help
```

Paket ini hanya berisi binary **Windows x64**. Platform lain belum didukung
lewat npm; untuk sementara pasang dari sumber:

```sh
cargo install --git https://github.com/rajadosa666/Leguscode --bin legus
```

# Konfigurasi

Buat `legus.json` di direktori kerja:

```json
{
  "providers": {
    "groq": {
      "type": "OpenAICompatible",
      "base_url": "https://api.groq.com/openai/v1",
      "api_key": "gsk_...",
      "model": "openai/gpt-oss-120b"
    }
  },
  "default_provider": "groq"
}
```

Lalu:

```powershell
legus run "Baca README.md dan ringkas isinya"
legus tui
```

# Isi paket

- `bin/legus.js` — shim Node yang menjalankan `legus.exe`
- `legus.exe` — binary Rust dengan static CRT, tanpa dependensi Visual C++ terpisah

Nama perintahnya `legus` karena ditentukan field `bin`, bukan nama paket.
