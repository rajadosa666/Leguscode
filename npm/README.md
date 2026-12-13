# Pemakaian

```powershell
npm install -g @wahanggaaa/legus
legus --help
```

Tanpa install global:

```powershell
npx @wahanggaaa/legus --help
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

# Platform

Saat ini paket binary hanya tersedia untuk **Windows x64**. Platform lain
memakai jalur `cargo install`.

Binary asli ada di paket `@wahanggaaa/legus-<platform>-<arch>` yang dipasang otomatis
sebagai optional dependency sesuai platform kamu.
