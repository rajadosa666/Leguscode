# Rencana pengembangan Legus

Dokumen ini mencatat rencana fitur yang belum ada, urutan pengerjaan, dan cara
memverifikasinya. Diperbarui setiap kali satu tahap selesai.

## Status saat ini

Sudah berjalan:

- Agent loop dengan tool calling, streaming SSE, retry 429/5xx.
- 8 tool: `read`, `write`, `edit`, `ls`, `grep`, `glob`, `git`, `bash`.
- Gerbang izin: `bash` selalu, `write`/`edit` saat ada UI.
- Mode `plan` (baca saja) dan `build`.
- Sesi SQLite, sidebar, `/sessions`, `--continue`.
- Provider OpenAI-compatible dan Anthropic, daftar model dari `/models`,
  tambah/ubah/hapus provider dari panel pengaturan.
- Token dan biaya, `AGENTS.md`, `@berkas`, markdown ringan, stempel waktu.
- Subagent lewat tool `task`: konteks terpisah, mode baca, kedalaman 1.
- Ringkasan konteks otomatis di 80% batas (bisa diatur), menjaga pasangan tool.
- Tool LSP `definition`, `references`, `diagnostics` lewat server dari
  `legus.json`; diagnostik ditempel setelah edit bila server sudah jalan.
- Klien MCP: transport stdio dan Streamable HTTP, tool muncul sebagai
  `mcp__<server>__<tool>`, izin sekali per server. Resources/prompts lewat
  tool sintetis `__list_resources`/`__read_resource`/`__list_prompts`/`__get_prompt`.
  Pagination nextCursor dan notifikasi list_changed ditangani.
- `legus undo` membatalkan perubahan berkas terakhir; `legus rewind` atau
  `/rewind` mengembalikan pesan ke sebelum permintaan terakhir.
- TUI: panel seragam, palette `ctrl+k`, penggulung, pilihan aksen.
- CI Windows (build + 57 test) dan paket npm `@wahanggaaa/legus`.

Belum ada: input gambar, proses latar.

## Prinsip

1. Satu fitur, satu commit, hijau di CI Windows sebelum push.
2. Setiap fitur menulis ke `legus.json` bila punya konfigurasi.
3. Tidak menambah dependensi bila stdlib cukup.
4. Fitur yang menyentuh kepercayaan pengguna (izin, tulis, shell) harus
   gagal ke arah aman.

---

## Keputusan yang sudah disepakati

| Hal | Keputusan |
|---|---|
| Ambang ringkasan konteks | Bisa diatur; bawaan **80%** dari batas konteks model |
| Mode izin | Tiga preset: `breeze`, `gale`, `hurricane` |
| Istilah | "sandbox" diganti "batas folder"; tidak ada sandbox OS (diblacklist) |
| Subagent | Selalu baca saja |
| Checkpoint | Hanya pesan; berkas tetap lewat `legus undo` |
| MCP | Desain di bawah dipakai dulu, diperbaiki menyusul |
| LSP | Bahasa pertama: Rust |
| Urutan | Ringkasan konteks -> mode izin -> checkpoint -> MCP -> LSP |

## 1. Ringkasan konteks (compaction) — SELESAI

**Tujuan**: percakapan panjang tidak kehilangan keputusan penting dan tidak
melebihi jendela konteks model.

**Sekarang**: riwayat dipotong di 20 pesan tanpa pandang isi.

**Desain**
- Hitung perkiraan token (karakter / 4) sebelum setiap permintaan.
- Bila pemakaian melewati **80%** dari batas konteks (`max_context` atau jendela
  model), ringkas pesan tertua menjadi satu pesan `system` berisi keputusan,
  berkas yang disentuh, dan tugas yang belum selesai.
- Ambang dapat diatur lewat `legus.json` (`compact_at_percent`, bawaan 80).
- Pemotongan selalu menjaga pasangan `assistant(tool_calls)` + `tool`.
- Tampilkan penanda di status bar: `ringkas 1` saat terjadi.

**Langkah**
1. Fungsi `estimate_tokens(&[Message])`.
2. `compact(messages, budget) -> Vec<Message>` dengan panggilan model ringkas.
3. Panggil di `run_agent` sebelum `chat_complete`.
4. Indikator di TUI dan `--stream`.

**Uji**: unit test pemotongan tidak memutus pasangan tool; test ringkasan
memakai mock provider.

**Risiko**: ringkasan bisa menghilangkan detail penting. Mitigasi: sertakan
daftar berkas yang pernah dibaca/ditulis.

**Ukuran**: sedang.

---

## 2. Tiga preset izin (breeze / gale / hurricane) — SELESAI

**Tujuan**: satu pilihan bernama, bukan izin yang menumpuk per tool.

**Desain**
- Di dalamnya dua knop terpisah, seperti deepseek-harness: *approval*
  (bertanya atau tidak) dan *batas folder* (boleh keluar direktori kerja atau
  tidak). Preset membungkus keduanya menjadi satu pilihan.

  | Preset | Approval | Batas folder |
  |---|---|---|
  | `breeze` | tanya `write`/`edit`/`bash` | ya |
  | `gale` (bawaan) | `write`/`edit` langsung, `bash` tanya | ya |
  | `hurricane` | semua langsung | tidak |

- Status bar menampilkan preset aktif; `hurricane` berwarna merah.
- Diubah dari panel pengaturan baris "Mode" atau `/mode breeze|gale|hurricane`.
- Hanya berlaku selama sesi, tidak ditulis ke `legus.json`.

**Batas folder**: pemeriksaan path pada tool berkas saja (menolak path absolut
dan `..`). Ini kebijakan path, **bukan sandbox OS** — tidak ada seccomp,
landlock, atau namespace, dan tidak akan ditambahkan.

**Langkah**
1. `enum PermissionMode` di runtime dengan `asks_write()`, `asks_shell()`,
   `free_paths()`.
2. `ToolRegistry::execute` menerima izin path; `validate_path` menghormatinya.
3. Gate runtime memakai preset, bukan nama tool saja.
4. Baris "Mode" di panel pengaturan, penanda status bar, perintah `/mode`.

**Uji**: mock provider meminta `write` di tiap preset; `breeze` meminta izin,
`gale`/`hurricane` tidak. Test path: `hurricane` menerima path absolut.

**Risiko**: `hurricane` melepas dua penjaga sekaligus. Mitigasi: penanda merah,
tidak dipersist, dan hanya berlaku untuk tool kita (shell bebas sejak awal).

**Ukuran**: kecil.

---

## 3. Subagent — SELESAI

**Tujuan**: pekerjaan riset atau penyuntingan besar dijalankan di konteks
terpisah, lalu diringkas ke agent utama.

**Desain**
- Tool baru `task` dengan argumen `prompt` dan `description`.
- Dijalankan di runtime, bukan di registry tool (perlu async).
- Subagent memakai percakapan kosong, system prompt sendiri, dan hanya tool
  baca (`read`, `ls`, `grep`, `glob`, `git`) kecuali mode build dan induk
  mengizinkan tulis.
- Batas: kedalaman 1 (subagent tidak boleh memanggil `task`), iterasi 8,
  satu penugasan per panggilan.
- Hasil: teks akhir subagent dikembalikan sebagai output tool ke induk.
- Izin di dalam subagent: tidak meminta, karena hanya tool baca.

**Langkah**
1. `run_agent` menerima `depth` dan `allow_task`.
2. `run_subagent(prompt, ...)` membungkus `run_agent` dengan riwayat kosong.
3. Intersepsi `tool_call.name == "task"` di loop induk.
4. Daftarkan `task` di registry agar terlihat model (parameter + deskripsi).
5. Indikator di TUI: `task: <description>` saat berjalan.

**Uji**: mock provider yang meminta `task`, lalu memastikan subagent dipanggil
sekali, hasilnya masuk sebagai pesan tool, dan `task` tidak tersedia di dalam
subagent.

**Risiko**: biaya ganda dan rekursi tak terbatas. Mitigasi: batas kedalaman
dan iterasi, serta tidak menampilkan `task` di dalam subagent.

**Ukuran**: sedang.

---

## 4. Checkpoint percakapan — SELESAI

**Tujuan**: kembali ke keadaan sebelum sebuah permintaan, termasuk berkas.

**Sekarang**: `legus undo` hanya mengembalikan satu berkas.

**Desain**
- Tabel `checkpoints(id, session_id, message_id, created_at)`.
- Setiap kali prompt dikirim, catat `message_id` terakhir.
- Restore: hapus pesan setelah checkpoint, kembalikan berkas dari catatan
  cadangan `.legus/backups.jsonl` sampai batas waktu checkpoint.
- Perintah `/undo` di TUI mengembalikan satu langkah; `legus undo --to <id>`
  untuk melompat.

**Langkah**
1. Migrasi tabel checkpoint.
2. Catat checkpoint di `send_prompt`.
3. Restore pesan + berkas.
4. Perintah CLI dan TUI.

**Uji**: test restore pesan; test restore berkas berantai.

**Risiko**: berkas yang diubah di luar agent tidak terlacak (sama seperti
Claude Code).

**Ukuran**: sedang.

---

## 5. Klien MCP — SELESAI (stdio + HTTP)

**Tujuan**: memakai tool dari server MCP (database, browser, issue tracker).

**Desain**
- Konfigurasi `mcp.servers` di `legus.json`: `command`, `args`, `env`.
- Transport stdio dengan JSON-RPC 2.0.
- Saat start: `initialize` → `tools/list`, daftarkan tool sebagai
  `mcp__<server>__<tool>`.
- `tools/call` meneruskan argumen dan mengembalikan teks.
- Timeout dan restart saat server mati; status di `/status`.

**Langkah**
1. Klien JSON-RPC minimal (baris per pesan).
2. Manajer server: spawn, handshake, daftar tool.
3. Jembatan ke `ToolRegistry`.
4. Tampilkan status server di `/status`.

**Uji**: server MCP tiruan (proses kecil) yang menyediakan satu tool; pastikan
tool muncul dan hasilnya kembali.

**Risiko**: server pihak ketiga menjalankan kode. Mitigasi: hanya server yang
didaftarkan pengguna, dan konfirmasi saat pertama dipakai.

**Ukuran**: besar.

---

## 6. LSP — SELESAI (klien minimal)

**Tujuan**: lompat ke definisi dan melihat diagnostik tanpa membaca berkas
satu per satu.

**Desain**
- Deteksi bahasa dari ekstensi, jalankan server sesuai konfigurasi
  `lsp.servers` (`rust-analyzer`, `typescript-language-server`, dll).
- Tool baru: `definition`, `references`, `diagnostics`.
- Diagnostik ditampilkan setelah `edit` berhasil.

**Langkah**
1. Klien JSON-RPC LSP (dipakai bersama MCP bila memungkinkan).
2. Manajer server per bahasa.
3. Tiga tool baca.

**Uji**: dengan `rust-analyzer` pada repo ini sendiri.

**Risiko**: server lambat dan berat; harus dimatikan saat menganggur.

**Ukuran**: besar.

---

## 7. Fitur pendukung

| Fitur | Desain singkat | Ukuran |
|---|---|---|
| Antrean prompt | Enter saat agen berjalan menyimpan ke antrean, dijalankan setelah selesai | kecil |
| Proses latar | `bash` dengan `background: true`, output dibaca lewat tool `logs` | sedang |
| Input gambar | Lampiran base64 ke pesan provider yang mendukung | sedang |
| `install.ps1` | Unduh rilis, ekstrak ke `%LOCALAPPDATA%\Legus\bin`, tambah PATH | kecil |
| Scoop/winget | Manifest terpisah di repo lain | kecil |

## Urutan pengerjaan

1. Ringkasan konteks — mencegah kegagalan pada sesi panjang.
2. Izin yang diingat — mengurangi gesekan harian.
3. Subagent — memperbesar kemampuan tanpa membanjiri konteks.
4. Checkpoint — pemulihan yang dapat dipercaya.
5. MCP — membuka ekosistem.
6. LSP — kualitas navigasi kode.
7. Fitur pendukung sesuai kebutuhan.

Setiap nomor berakhir dengan `cargo test`, CI Windows hijau, dan pembaruan
bagian Status di dokumen ini.

## Keputusan: TUI saja

CLI non-interaktif dihapus. `legus` tanpa argumen membuka TUI; yang tersisa
hanya flag nilai-awal (`--provider`, `--session`, `--continue`,
`--permissions`) dan `--help`/`--version`. Perintah `run`, `undo`, `rewind`,
dan `sessions` pindah ke dalam TUI sebagai `/undo`, `/rewind`, dan `/sessions`.
Konsekuensinya: tidak ada lagi pemakaian dari skrip atau CI.

## Di luar cakupan

- GUI desktop (proyek ini CLI/TUI).
- Auto-update biner.
- Multi-agent paralel dalam satu permintaan.
- Sandbox OS tingkat kernel untuk `bash`.
