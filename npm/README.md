# leguscode

Agen coding TUI berbahasa Rust: agent loop, tool, sesi, dan TUI.

## Instalasi

```powershell
npm install -g leguscode
legus --help
```

Tanpa install global:

```powershell
npx leguscode --help
```

Paket memuat biner **Windows x64** dan **Linux x64**. Rilis `0.1.3` masih hanya
Windows x64; tag berikutnya memuat keduanya. macOS dan ARM belum didukung lewat
npm, pasang dari sumber:

```sh
cargo install --git https://github.com/rajadosa666/Leguscode --bin legus
```

## Pemakaian

```powershell
legus                   # buka TUI
legus --provider groq   # provider awal
legus --continue        # lanjut sesi terakhir
```

Di dalam TUI: ketik prompt lalu Enter, `/` membuka perintah, `@` memilih berkas,
`tab` berganti plan/build, `f1` bantuan, `esc` membatalkan agen yang berjalan.

## Konfigurasi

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

## Isi paket

- `bin/legus.js` — shim Node yang memilih biner sesuai platform
- `legus.exe` — biner Windows x64, static CRT, tanpa Visual C++ terpisah
- `legus` — biner Linux x64 musl statis, jalan di distro apa pun

Nama perintahnya `legus` karena ditentukan field `bin`, bukan nama paket.
